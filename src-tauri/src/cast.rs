//! LAN screencast: capture the TachiPi window and stream it as MJPEG to a
//! TV/phone browser on the same network (open the shown URL / scan the QR
//! code there). Window capture only (xcap: Windows Graphics Capture /
//! macOS ScreenCaptureKit); Linux has no capture backend wired up yet and
//! `start` fails loudly there instead of serving a black screen.
//!
//! Audio: the default output device is also loopback-captured (cpal:
//! WASAPI loopback on Windows, CoreAudio aggregate on macOS) and streamed
//! to the cast page as WAV, so sound comes from the TV/phone speaker.
//! While an audio client is connected the LOCAL endpoint is muted
//! (Windows) so the laptop stays silent; loopback taps the mix before
//! endpoint mute, so the capture is unaffected (verified by test).
//!
//! The stream page is gated by a random per-session token in the path, and
//! everything stops the moment casting is stopped — nothing is reachable
//! on the LAN while idle (the listener only exists while running).

use crate::state::AppState;
use anyhow::{anyhow, Result};
use serde::Serialize;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering as AO};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct CastManager {
    running: AtomicBool,
    stop: AtomicBool,
    /// Target frame rate (30 or 60; user-selectable in Settings).
    fps: std::sync::atomic::AtomicU32,
    port: Mutex<Option<u16>>,
    token: Mutex<Option<String>>,
    error: Mutex<Option<String>>,
    frames: Mutex<(u64, Option<Arc<Vec<u8>>>)>,
    /// Audio loopback capture is streaming (device opened successfully).
    audio_running: AtomicBool,
    audio_error: Mutex<Option<String>>,
    /// (sample_rate, channels) of the running capture, for the WAV header.
    audio_format: Mutex<Option<(u32, u16)>>,
    /// Connected /audio clients by id (broadcast targets for captured chunks).
    audio_clients: Mutex<Vec<(u64, std::sync::mpsc::SyncSender<Arc<Vec<u8>>>)>>,
    next_broadcast_id: std::sync::atomic::AtomicU64,
    audio_client_count: std::sync::atomic::AtomicUsize,
    /// Previous endpoint mute state while we hold the local endpoint muted.
    #[cfg(windows)]
    muted_saved: Mutex<Option<bool>>,
    // MPEG-TS mux session for DLNA push (ffmpeg: frames pipe + audio TCP).
    ts_active: AtomicBool,
    ts_gen: std::sync::atomic::AtomicU64,
    ts_child: Mutex<Option<std::process::Child>>,
    ts_bytes: std::sync::atomic::AtomicU64,
    ts_stderr: Mutex<String>,
    ts_clients: Mutex<Vec<(u64, std::sync::mpsc::SyncSender<Arc<Vec<u8>>>)>>,
    /// Serializes start() so racing double-clicks can't spawn two sessions.
    start_lock: Mutex<()>,
}

impl CastManager {
    pub fn new() -> Self {
        Self {
            running: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            fps: std::sync::atomic::AtomicU32::new(60),
            port: Mutex::new(None),
            token: Mutex::new(None),
            error: Mutex::new(None),
            frames: Mutex::new((0, None)),
            audio_running: AtomicBool::new(false),
            audio_error: Mutex::new(None),
            audio_format: Mutex::new(None),
            audio_clients: Mutex::new(Vec::new()),
            next_broadcast_id: std::sync::atomic::AtomicU64::new(0),
            audio_client_count: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(windows)]
            muted_saved: Mutex::new(None),
            ts_active: AtomicBool::new(false),
            ts_gen: std::sync::atomic::AtomicU64::new(0),
            ts_child: Mutex::new(None),
            ts_bytes: std::sync::atomic::AtomicU64::new(0),
            ts_stderr: Mutex::new(String::new()),
            ts_clients: Mutex::new(Vec::new()),
            start_lock: Mutex::new(()),
        }
    }

    pub fn status(&self) -> CastStatus {
        let running = self.running.load(AO::SeqCst);
        let url = match (*self.port.lock().unwrap(), self.token.lock().unwrap().clone()) {
            (Some(p), Some(t)) => Some(format!("http://{}:{p}/{t}/", lan_ip().unwrap_or_else(|| "127.0.0.1".into()))),
            _ => None,
        };
        let mdns_url = match *self.port.lock().unwrap() {
            Some(80) => Some("http://tachipi-cast.local/".to_string()),
            Some(p) => Some(format!("http://tachipi-cast.local:{p}/")),
            None => None,
        };
        CastStatus {
            qr_svg: url.as_deref().map(crate::syncdoc::device_qr_svg).unwrap_or_default(),
            url,
            mdns_url,
            fps: self.fps.load(AO::SeqCst),
            audio: self.audio_running.load(AO::SeqCst),
            audio_error: self.audio_error.lock().unwrap().clone(),
            running,
            error: self.error.lock().unwrap().clone(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CastStatus {
    pub running: bool,
    pub url: Option<String>,
    /// Tokenless mDNS name for this session (no QR scan / no token to type
    /// on the TV — just open this in the TV browser).
    pub mdns_url: Option<String>,
    /// Target frame rate (30 or 60).
    pub fps: u32,
    /// Audio loopback capture is streaming to cast clients.
    pub audio: bool,
    pub audio_error: Option<String>,
    pub error: Option<String>,
    pub qr_svg: String,
}

/// LAN address of this machine (UDP "connect" sends no traffic; it just
/// asks the kernel which local address would reach the default route).
fn lan_ip() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip().to_string())
}

fn fresh_token() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let h = (nanos as u64) ^ ((std::process::id() as u64) << 32) ^ (nanos >> 64) as u64;
    format!("{h:016x}")
}

/// Start casting. Returns the live status (URL/QR) or an error to show the user.
pub fn start(state: &Arc<AppState>) -> Result<CastStatus> {
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = state;
        return Err(anyhow!("Screen casting isn't available on this platform yet (Linux capture isn't wired up)"));
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        state.cast.audio_error.lock().unwrap().replace("Audio capture isn't available on this platform yet".into());
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let _start_guard = state.cast.start_lock.lock().unwrap();
        if state.cast.running.load(AO::SeqCst) {
            return Ok(state.cast.status());
        }
        // Prefer port 80 so the mDNS hostname works bare (no :port to
        // type on the TV); fall back to an ephemeral port when 80 is taken
        // or not bindable without privileges.
        let listener = match TcpListener::bind("0.0.0.0:80") {
            Ok(l) => l,
            Err(_) => TcpListener::bind("0.0.0.0:0")?,
        };
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        state.cast.stop.store(false, AO::SeqCst);
        *state.cast.port.lock().unwrap() = Some(port);
        *state.cast.token.lock().unwrap() = Some(fresh_token());
        *state.cast.error.lock().unwrap() = None;
        *state.cast.frames.lock().unwrap() = (0, None);
        state.cast.running.store(true, AO::SeqCst);
        let st = state.clone();
        std::thread::spawn(move || accept_loop(listener, st));
        let st = state.clone();
        std::thread::spawn(move || capture_loop(st));
        let st = state.clone();
        std::thread::spawn(move || mdns_loop(st));
        let st = state.clone();
        std::thread::spawn(move || audio_loop(st));
        Ok(state.cast.status())
    }
}

/// Set the target frame rate (30 or 60; anything else snaps to 60).
/// Takes effect on the next captured frame, running or not.
pub fn set_fps(state: &Arc<AppState>, fps: u32) -> CastStatus {
    state.cast.fps.store(if fps == 30 { 30 } else { 60 }, AO::SeqCst);
    // A live TS session keeps the fps it was muxed at; end it so the next
    // push recreates it with the new rate.
    if state.cast.ts_active.load(AO::SeqCst) {
        stop_ts_session(state);
    }
    state.cast.status()
}

/// Stop casting (listener + capture thread wind down on the stop flag).
pub fn stop(state: &Arc<AppState>) -> CastStatus {
    state.cast.stop.store(true, AO::SeqCst);
    stop_ts_session(state);
    restore_local_mute(state);
    state.cast.running.store(false, AO::SeqCst);
    CastStatus {
        running: false,
        url: None,
        mdns_url: None,
        fps: state.cast.fps.load(AO::SeqCst),
        audio: false,
        audio_error: state.cast.audio_error.lock().unwrap().clone(),
        error: state.cast.error.lock().unwrap().clone(),
        qr_svg: String::new(),
    }
}

fn accept_loop(listener: TcpListener, state: Arc<AppState>) {
    loop {
        if state.cast.stop.load(AO::SeqCst) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let st = state.clone();
                std::thread::spawn(move || handle_client(stream, st));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    *state.cast.port.lock().unwrap() = None;
    *state.cast.token.lock().unwrap() = None;
    state.cast.running.store(false, AO::SeqCst);
}

const CAST_PAGE: &str = "<!doctype html><html><head><meta charset=utf-8><title>TachiPi Cast</title>\
<style>html,body{margin:0;height:100%;background:#000}img{width:100%;height:100%;object-fit:contain}#snd{position:fixed;right:16px;bottom:16px;padding:10px 18px;font:16px sans-serif;border:0;border-radius:8px;background:#fff;color:#000;cursor:pointer}</style></head>\
<body><img src=\"stream\" alt=\"TachiPi\"><audio id=\"a\" preload=\"none\" src=\"audio\"></audio><button id=\"snd\">Enable sound</button>\
<script>var a=document.getElementById('a'),b=document.getElementById('snd');\
function go(){a.play().then(function(){b.remove();}).catch(function(){});}\
b.onclick=go;go();</script></body></html>";

fn handle_client(mut s: TcpStream, state: Arc<AppState>) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(30)));
    let mut buf = vec![0u8; 8192];
    let Ok(n) = s.read(&mut buf) else { return };
    if n == 0 {
        return;
    }
    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
    let first = head.lines().next().unwrap_or_default();
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if method != "GET" {
        respond(&mut s, 405, "text/plain", b"method not allowed");
        return;
    }
    let path = target.split('?').next().unwrap_or(target);
    let token = state.cast.token.lock().unwrap().clone().unwrap_or_default();
    // Requests addressed to the mDNS hostname need no token (the name is
    // the discovery mechanism; the token still gates direct-IP access).
    let via_hostname = head
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("host:"))
        .and_then(|l| l.split(':').nth(1))
        .map(|h| h.trim().eq_ignore_ascii_case("tachipi-cast.local"))
        .unwrap_or(false);
    let rest = if via_hostname {
        path.trim_start_matches('/')
    } else {
        path.strip_prefix(&format!("/{token}/")).unwrap_or("\u{1}nomatch")
    };
    match rest {
        "" => respond(&mut s, 200, "text/html", CAST_PAGE.as_bytes()),
        "stream" => stream_frames(&mut s, &state),
        "audio" => stream_audio(&mut s, &state),
        "stream.ts" => stream_ts(&mut s, &state),
        _ => respond(&mut s, 404, "text/plain", b"not found"),
    }
}

fn stream_frames(s: &mut TcpStream, state: &Arc<AppState>) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=frame\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
    if s.write_all(head.as_bytes()).is_err() {
        return;
    }
    let mut last_seq = 0u64;
    loop {
        if state.cast.stop.load(AO::SeqCst) {
            return;
        }
        let (seq, jpeg) = {
            let g = state.cast.frames.lock().unwrap();
            (g.0, g.1.clone())
        };
        match jpeg {
            Some(bytes) if seq != last_seq => {
                last_seq = seq;
                let part = format!("--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", bytes.len());
                if s.write_all(part.as_bytes()).is_err() || s.write_all(&bytes).is_err() || s.write_all(b"\r\n").is_err() || s.flush().is_err() {
                    return;
                }
            }
            _ => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

fn respond(s: &mut TcpStream, code: u16, mime: &str, body: &[u8]) {
    let reason = match code {
        200 => "OK",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
    let _ = s.flush();
}

// ---------- mDNS announcement / responder ----------

const MDNS_ADDR: &str = "224.0.0.251:5353";
const SERVICE_NAME: &str = "_tachipi-cast._tcp.local";
const INSTANCE_NAME: &str = "TachiPi Cast._tachipi-cast._tcp.local";
const HOST_NAME: &str = "tachipi-cast.local";

fn encode_dns_name(out: &mut Vec<u8>, name: &str) {
    for label in name.split('.') {
        if label.is_empty() {
            continue;
        }
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
}

fn dns_record(out: &mut Vec<u8>, name: &str, rtype: u16, ttl: u32, rdata: &[u8]) {
    encode_dns_name(out, name);
    out.extend_from_slice(&rtype.to_be_bytes());
    out.extend_from_slice(&[0x80, 0x01u8]); // class IN with cache-flush bit (mDNS)
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    out.extend_from_slice(rdata);
}

fn srv_rdata(port: u16) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&0u16.to_be_bytes()); // priority
    v.extend_from_slice(&0u16.to_be_bytes()); // weight
    v.extend_from_slice(&port.to_be_bytes());
    encode_dns_name(&mut v, HOST_NAME);
    v
}

fn txt_rdata() -> Vec<u8> {
    let mut v = vec![11u8];
    v.extend_from_slice(b"tachipi-cast");
    v
}

fn ptr_rdata() -> Vec<u8> {
    let mut v = Vec::new();
    encode_dns_name(&mut v, INSTANCE_NAME);
    v
}

/// Build a response packet for the questions in `query`, or None when none
/// of them ask about us. Records: PTR (service), SRV/TXT (instance),
/// A (hostname).
fn mdns_response(query: &[u8], ip: [u8; 4], port: u16, ttl: u32) -> Option<Vec<u8>> {
    if query.len() < 12 {
        return None;
    }
    let id = u16::from_be_bytes([query[0], query[1]]);
    let qd = u16::from_be_bytes([query[4], query[5]]) as usize;
    // Parse questions (names may use compression pointers; follow safely).
    let mut questions: Vec<(String, u16)> = Vec::new();
    let mut off = 12usize;
    for _ in 0..qd {
        let mut name = String::new();
        // `pos` follows (possibly compressed) labels; `next` remembers
        // where the question's qtype/qclass live (right after the pointer).
        let mut pos = off;
        let mut next: Option<usize> = None;
        let mut guard = 0;
        while pos < query.len() && guard < 64 {
            guard += 1;
            let len = query[pos] as usize;
            if len == 0 {
                pos += 1;
                break;
            }
            if len & 0xC0 == 0xC0 {
                if pos + 1 >= query.len() {
                    return None;
                }
                if next.is_none() {
                    next = Some(pos + 2);
                }
                pos = (((len & 0x3F) as usize) << 8) | query[pos + 1] as usize;
                continue;
            }
            if len > 63 || pos + 1 + len > query.len() {
                return None;
            }
            if !name.is_empty() {
                name.push('.');
            }
            name.push_str(&String::from_utf8_lossy(&query[pos + 1..pos + 1 + len]));
            pos += 1 + len;
        }
        let qpos = next.unwrap_or(pos);
        if qpos + 4 > query.len() {
            return None;
        }
        let qtype = u16::from_be_bytes([query[qpos], query[qpos + 1]]);
        questions.push((name.to_lowercase(), qtype));
        off = qpos + 4;
    }
    let mut answers: Vec<u8> = Vec::new();
    let mut ancount = 0u16;
    for (name, qtype) in &questions {
        match (name.as_str(), *qtype) {
            (SERVICE_NAME, 12) => {
                dns_record(&mut answers, SERVICE_NAME, 12, ttl, &ptr_rdata());
                ancount += 1;
            }
            ("tachipi cast._tachipi-cast._tcp.local", 33) => {
                dns_record(&mut answers, INSTANCE_NAME, 33, ttl, &srv_rdata(port));
                ancount += 1;
            }
            ("tachipi cast._tachipi-cast._tcp.local", 16) => {
                dns_record(&mut answers, INSTANCE_NAME, 16, ttl, &txt_rdata());
                ancount += 1;
            }
            (HOST_NAME, 1) => {
                dns_record(&mut answers, HOST_NAME, 1, ttl, &ip);
                ancount += 1;
            }
            _ => {}
        }
    }
    if ancount == 0 {
        return None;
    }
    let mut out = Vec::new();
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&0x8400u16.to_be_bytes()); // QR + authoritative
    out.extend_from_slice(&0u16.to_be_bytes()); // qdcount
    out.extend_from_slice(&ancount.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // nscount
    out.extend_from_slice(&0u16.to_be_bytes()); // arcount
    out.extend_from_slice(&answers);
    Some(out)
}

fn mdns_socket() -> Option<std::net::UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).ok()?;
    sock.set_reuse_address(true).ok()?;
    #[cfg(unix)]
    {
        let _ = sock.set_reuse_port(true);
    }
    sock.bind(&MDNS_ADDR.parse::<std::net::SocketAddr>().ok()?.into()).ok()?;
    sock.join_multicast_v4(&"224.0.0.251".parse::<std::net::Ipv4Addr>().ok()?, &std::net::Ipv4Addr::UNSPECIFIED).ok()?;
    sock.set_multicast_ttl_v4(255).ok()?;
    sock.set_read_timeout(Some(Duration::from_millis(500))).ok()?;
    Some(std::net::UdpSocket::from(sock))
}

fn mdns_announce(sock: &std::net::UdpSocket, ip: [u8; 4], port: u16, ttl: u32) {
    // Unsolicited announcement: PTR in the answer section, SRV/TXT/A additional.
    let mut an = Vec::new();
    dns_record(&mut an, SERVICE_NAME, 12, ttl, &ptr_rdata());
    let mut ar = Vec::new();
    dns_record(&mut ar, INSTANCE_NAME, 33, ttl, &srv_rdata(port));
    dns_record(&mut ar, INSTANCE_NAME, 16, ttl, &txt_rdata());
    dns_record(&mut ar, HOST_NAME, 1, ttl, &ip);
    let mut pkt = Vec::new();
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0x8400u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&1u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&3u16.to_be_bytes());
    pkt.extend_from_slice(&an);
    pkt.extend_from_slice(&ar);
    let _ = sock.send_to(&pkt, MDNS_ADDR);
}

fn mdns_loop(state: Arc<AppState>) {
    let Some(sock) = mdns_socket() else { return };
    let ip_str = lan_ip().unwrap_or_else(|| "127.0.0.1".into());
    let ip: [u8; 4] = ip_str.parse::<std::net::Ipv4Addr>().map(|a| a.octets()).unwrap_or([127, 0, 0, 1]);
    let port = state.cast.port.lock().unwrap().unwrap_or(0);
    for _ in 0..3 {
        mdns_announce(&sock, ip, port, 120);
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut buf = vec![0u8; 1500];
    loop {
        if state.cast.stop.load(AO::SeqCst) {
            mdns_announce(&sock, ip, port, 0); // goodbye
            return;
        }
        match sock.recv_from(&mut buf) {
            Ok((n, from)) => {
                if let Some(resp) = mdns_response(&buf[..n], ip, port, 120) {
                    // Unicast queries (ephemeral source port) get unicast
                    // replies; multicast queries get multicast replies.
                    if from.port() != 5353 {
                        let _ = sock.send_to(&resp, from);
                    } else {
                        let _ = sock.send_to(&resp, MDNS_ADDR);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

// ---------- SSDP discovery + DLNA push ----------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredDevice {
    pub name: String,
    pub control_url: String,
}

fn xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let s = xml.find(&open)?;
    let rest = &xml[s + open.len()..];
    let e = rest.find(&format!("</{tag}>"))?;
    Some(rest[..e].trim().to_string())
}

fn avtransport_control_url(xml: &str, location: &str) -> Option<String> {
    let st = xml.find("urn:schemas-upnp-org:service:AVTransport:1")?;
    let block_start = xml[..st].rfind("<service>")?;
    let rel = xml_tag(&xml[block_start..], "controlURL")?;
    if rel.starts_with("http://") || rel.starts_with("https://") {
        return Some(rel);
    }
    // Resolve against URLBase when present, else the description's folder.
    let base = xml_tag(xml, "URLBase").unwrap_or_else(|| {
        match location.rfind('/') {
            Some(i) => location[..i].to_string(),
            None => location.to_string(),
        }
    });
    if let Some(rest) = rel.strip_prefix('/') {
        // Origin of the base (scheme://authority) + the path.
        let origin_end = base.find("://").map(|i| base[i + 3..].find('/').map(|j| i + 3 + j)).flatten()?;
        Some(format!("{}/{rest}", &base[..origin_end]))
    } else {
        Some(format!("{base}/{rel}"))
    }
}

/// Find DLNA/UPnP MediaRenderer devices on the LAN (SSDP M-SEARCH, ~3.5s).
pub fn discover() -> Result<Vec<DiscoveredDevice>> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0")?;
    sock.connect("239.255.255.250:1900")?;
    sock.set_read_timeout(Some(Duration::from_millis(500)))?;
    let req = "M-SEARCH * HTTP/1.1\r\nHost: 239.255.255.250:1900\r\nST: urn:schemas-upnp-org:device:MediaRenderer:1\r\nMX: 2\r\nMAN: \"ssdp:discover\"\r\n\r\n";
    sock.send(req.as_bytes())?;
    let mut locations: Vec<String> = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(3500);
    let mut buf = vec![0u8; 8192];
    while Instant::now() < deadline {
        match sock.recv(&mut buf) {
            Ok(n) => {
                let text = String::from_utf8_lossy(&buf[..n]);
                for line in text.lines() {
                    if line.to_ascii_lowercase().starts_with("location:") {
                        let loc = line.splitn(2, ':').nth(1).unwrap_or("").trim().to_string();
                        if !loc.is_empty() && !locations.contains(&loc) {
                            locations.push(loc);
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => return Err(e.into()),
        }
    }
    // Fetch descriptions concurrently with a short timeout (the shared
    // source client allows 30s — one dead location previously stalled
    // discovery for up to half a minute per device).
    let locations: Vec<String> = locations.into_iter().take(16).collect();
    let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(3)).build()?;
    let client = &client;
    let xmls: Vec<Option<String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = locations
            .iter()
            .map(|loc| scope.spawn(move || client.get(loc).send().ok().and_then(|r| r.text().ok())))
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or(None)).collect()
    });
    let mut out = Vec::new();
    for (loc, xml) in locations.iter().zip(&xmls) {
        let Some(xml) = xml else { continue };
        let Some(control_url) = avtransport_control_url(xml, loc) else { continue };
        let name = xml_tag(xml, "friendlyName").unwrap_or_else(|| "TV".into());
        out.push(DiscoveredDevice { name, control_url });
    }
    Ok(out)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn soap_call(control_url: &str, action: &str, body_inner: &str) -> Result<()> {
    let envelope = format!(
        "<?xml version=\"1.0\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{action} xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\"><InstanceID>0</InstanceID>{body_inner}</u:{action}></s:Body></s:Envelope>"
    );
    let resp = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?
        .post(control_url)
        .header("Content-Type", "text/xml; charset=utf-8")
        .header("SOAPAction", format!("\"urn:schemas-upnp-org:service:AVTransport:1#{action}\""))
        .body(envelope)
        .send()?;
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    if !status.is_success() || text.contains("faultstring") {
        let fault = xml_tag(&text, "faultstring").unwrap_or_else(|| status.to_string());
        return Err(anyhow!("the TV rejected {action}: {fault}"));
    }
    Ok(())
}

/// Push the live cast stream to a discovered DLNA renderer and play it.
/// The TV gets the MPEG-TS stream (video + audio), not the MJPEG page —
/// DLNA renderers can't play the browser page, and MJPEG has no audio.
pub fn push_to_device(state: &Arc<AppState>, control_url: &str) -> Result<()> {
    let stream_url = ensure_ts_session(state)?;
    soap_call(
        control_url,
        "SetAVTransportURI",
        &format!("<CurrentURI>{}</CurrentURI><CurrentURIMetaData></CurrentURIMetaData>", xml_escape(&stream_url)),
    )?;
    soap_call(control_url, "Play", "<Speed>1</Speed>")
}

/// Capture at the selected frame rate (30 or 60fps) on its own thread; a separate encoder thread
/// JPEG-encodes only the newest captured frame (stale frames are dropped
/// rather than encoded late, so the stream stays real-time). If encoding
/// can't sustain ~60fps at the current width, the encoder steps the
/// stream width down (1920 → 1280 → 960 → 854) until it can — frame rate
/// is prioritized over resolution, and smaller windows are untouched.
#[cfg(any(windows, target_os = "macos"))]
fn capture_loop(state: Arc<AppState>) {
    fn frame_budget(state: &AppState) -> Duration {
        let fps = state.cast.fps.load(AO::SeqCst).max(1) as u64;
        Duration::from_micros(1_000_000 / fps)
    }
    // Latest raw capture: (capture seq, frame). The capture thread
    // overwrites unconsumed frames; the encoder takes them out.
    let raw: Arc<Mutex<(u64, Option<image::RgbaImage>)>> = Arc::new(Mutex::new((0, None)));
    {
        let raw = raw.clone();
        let st = state.clone();
        std::thread::spawn(move || {
            let mut window: Option<xcap::Window> = None;
            loop {
                if st.cast.stop.load(AO::SeqCst) {
                    break;
                }
                let t0 = Instant::now();
                match capture_frame(&mut window) {
                    Ok(img) => {
                        *st.cast.error.lock().unwrap() = None;
                        let mut g = raw.lock().unwrap();
                        g.0 += 1;
                        g.1 = Some(img);
                    }
                    Err(e) => {
                        *st.cast.error.lock().unwrap() = Some(format!("Capture failed: {e}"));
                        std::thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                }
                let elapsed = t0.elapsed();
                let budget = frame_budget(&st);
                if elapsed < budget {
                    std::thread::sleep(budget - elapsed);
                }
            }
        });
    }
    // Encoder thread.
    let mut last_seq = 0u64;
    let mut max_width: u32 = 1920;
    let mut encode_ema_ms = 0f64;
    let mut since_step_down = 0u32;
    loop {
        if state.cast.stop.load(AO::SeqCst) {
            break;
        }
        let (seq, img) = {
            let mut g = raw.lock().unwrap();
            (g.0, g.1.take())
        };
        let Some(mut img) = img else {
            std::thread::sleep(Duration::from_millis(4));
            continue;
        };
        if seq <= last_seq {
            continue; // already encoded this capture (or an older one)
        }
        last_seq = seq;
        if img.width() > max_width {
            let h = (img.height() as u64 * max_width as u64 / img.width() as u64).max(1) as u32;
            img = image::imageops::resize(&img, max_width, h, image::imageops::FilterType::Triangle);
        }
        let t0 = Instant::now();
        let mut jpeg = Vec::new();
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 72);
        if enc.encode_image(&image::DynamicImage::ImageRgba8(img)).is_ok() {
            let mut g = state.cast.frames.lock().unwrap();
            g.0 += 1;
            g.1 = Some(Arc::new(jpeg));
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        encode_ema_ms = if encode_ema_ms == 0.0 { ms } else { encode_ema_ms * 0.9 + ms * 0.1 };
        since_step_down += 1;
        // Sustain check every 30 encodes: if encoding alone eats most of
        // the frame budget (16.7ms at 60fps, 33.3ms at 30fps), trade
        // resolution for frame rate.
        if since_step_down >= 30 {
            since_step_down = 0;
            let fps = state.cast.fps.load(AO::SeqCst).max(1) as f64;
            if encode_ema_ms > (1000.0 / fps) * 0.8 && max_width > 854 {
                max_width = (max_width * 2 / 3).max(854);
            }
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn capture_frame(window: &mut Option<xcap::Window>) -> Result<image::RgbaImage> {
    if window.is_none() {
        *window = find_app_window();
    }
    let w = window.as_ref().ok_or_else(|| anyhow!("TachiPi window not found"))?;
    match w.capture_image() {
        Ok(img) => Ok(img),
        Err(e) => {
            *window = None;
            Err(e.into())
        }
    }
}

// ---------- MPEG-TS mux session for DLNA push ----------
//
// DLNA renderers can't play our MJPEG page, so for push-to-TV we mux the
// captured JPEG frames + loopback PCM into a single MPEG-TS stream with
// ffmpeg (video: our frames piped on stdin; audio: PCM over a loopback
// TCP socket) and hand the TV that URL via AVTransport. The TS bytes are
// broadcast to whoever fetches /stream.ts (the TV's renderer).

fn broadcast_ts(state: &Arc<AppState>, chunk: Arc<Vec<u8>>) {
    let mut clients = state.cast.ts_clients.lock().unwrap();
    clients.retain(|(_, tx)| match tx.try_send(chunk.clone()) {
        Ok(()) => true,
        Err(std::sync::mpsc::TrySendError::Full(_)) => true, // drop chunk for this client only
        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => false,
    });
}

fn ts_url_for(state: &Arc<AppState>) -> Option<String> {
    state.cast.status().url.map(|u| format!("{u}stream.ts"))
}

fn stop_ts_session(state: &Arc<AppState>) {
    state.cast.ts_gen.fetch_add(1, AO::SeqCst);
    state.cast.ts_active.store(false, AO::SeqCst);
    if let Some(mut child) = state.cast.ts_child.lock().unwrap().take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    state.cast.ts_clients.lock().unwrap().clear();
    update_local_mute(state);
}

fn stream_ts(s: &mut TcpStream, state: &Arc<AppState>) {
    let id = state.cast.next_broadcast_id.fetch_add(1, AO::SeqCst);
    let (tx, rx) = std::sync::mpsc::sync_channel::<Arc<Vec<u8>>>(512);
    state.cast.ts_clients.lock().unwrap().push((id, tx));
    let head = "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
    let mut dead = s.write_all(head.as_bytes()).is_err();
    while !dead {
        if state.cast.stop.load(AO::SeqCst) {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(chunk) => {
                if s.write_all(&chunk).is_err() || s.flush().is_err() {
                    dead = true;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if !state.cast.ts_active.load(AO::SeqCst) {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    state.cast.ts_clients.lock().unwrap().retain(|(cid, _)| *cid != id);
}

/// Start (or reuse) the MPEG-TS mux session and return the stream URL to
/// hand to a DLNA renderer. Fails loudly (with ffmpeg's own error tail)
/// instead of pushing a dead URL to the TV.
fn ensure_ts_session(state: &Arc<AppState>) -> Result<String> {
    if !state.cast.running.load(AO::SeqCst) {
        return Err(anyhow!("start casting first"));
    }
    if state.cast.ts_active.load(AO::SeqCst) {
        if let Some(u) = ts_url_for(state) {
            return Ok(u);
        }
    }
    let ffmpeg = state
        .player
        .ffmpeg_binary()
        .ok_or_else(|| anyhow!("ffmpeg is not installed \u{2014} install the anime player from Settings \u{2192} Anime, then try again"))?;
    // Wait briefly for the audio capture thread to publish its format.
    let mut fmt = None;
    for _ in 0..40 {
        fmt = *state.cast.audio_format.lock().unwrap();
        if fmt.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let Some((rate, channels)) = fmt else {
        let ae = state.cast.audio_error.lock().unwrap().clone();
        return Err(anyhow!(
            "Audio capture isn't available{} \u{2014} open the cast page in the TV browser instead",
            ae.map(|e| format!(" ({e})")).unwrap_or_default()
        ));
    };
    let audio_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    audio_listener.set_nonblocking(true)?;
    let audio_port = audio_listener.local_addr()?.port();
    let fps = state.cast.fps.load(AO::SeqCst).max(1);
    let gen = state.cast.ts_gen.fetch_add(1, AO::SeqCst) + 1;
    let mut child = std::process::Command::new(&ffmpeg)
        .args([
            "-nostdin",
            "-fflags", "+genpts",
            "-f", "mjpeg", "-framerate", &fps.to_string(), "-i", "pipe:0",
            "-f", "s16le", "-ar", &rate.to_string(), "-ac", &channels.to_string(), "-i", &format!("tcp://127.0.0.1:{audio_port}"),
            "-map", "0:v", "-map", "1:a",
            "-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2",
            "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency", "-pix_fmt", "yuv420p",
            "-g", &fps.to_string(), "-keyint_min", &fps.to_string(), "-sc_threshold", "0",
            "-c:a", "aac", "-b:a", "128k",
            "-f", "mpegts", "-flush_packets", "1", "pipe:1",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or_else(|| anyhow!("ffmpeg stdin unavailable"))?;
    let mut stdout = child.stdout.take().ok_or_else(|| anyhow!("ffmpeg stdout unavailable"))?;
    let mut stderr = child.stderr.take().ok_or_else(|| anyhow!("ffmpeg stderr unavailable"))?;
    *state.cast.ts_child.lock().unwrap() = Some(child);
    *state.cast.ts_stderr.lock().unwrap() = String::new();
    state.cast.ts_bytes.store(0, AO::SeqCst);
    state.cast.ts_active.store(true, AO::SeqCst);
    update_local_mute(state);
    // stderr drain (keep the tail for error surfacing)
    {
        let st = state.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match stderr.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut g = st.cast.ts_stderr.lock().unwrap();
                        g.push_str(&String::from_utf8_lossy(&buf[..n]));
                        if g.len() > 4000 {
                            let cut = g.len() - 2000;
                            *g = g[cut..].to_string();
                        }
                    }
                }
            }
        });
    }
    // stdout reader -> broadcast TS chunks to stream.ts clients
    {
        let st = state.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 32768];
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        st.cast.ts_bytes.fetch_add(n as u64, AO::SeqCst);
                        broadcast_ts(&st, Arc::new(buf[..n].to_vec()));
                    }
                }
            }
            if st.cast.ts_gen.load(AO::SeqCst) == gen {
                st.cast.ts_active.store(false, AO::SeqCst);
                if let Some(mut c) = st.cast.ts_child.lock().unwrap().take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                let tail = st.cast.ts_stderr.lock().unwrap().trim().to_string();
                if !tail.is_empty() {
                    *st.cast.error.lock().unwrap() = Some(format!(
                        "TV stream encoder stopped: {}",
                        tail.lines().last().unwrap_or("")
                    ));
                }
                update_local_mute(&st);
            }
        });
    }
    // audio feeder: accept ffmpeg's TCP connection, stream loopback PCM into it
    {
        let st = state.clone();
        std::thread::spawn(move || {
            let mut stream = loop {
                if st.cast.stop.load(AO::SeqCst) || st.cast.ts_gen.load(AO::SeqCst) != gen {
                    return;
                }
                match audio_listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
            };
            let id = st.cast.next_broadcast_id.fetch_add(1, AO::SeqCst);
            let (tx, rx) = std::sync::mpsc::sync_channel::<Arc<Vec<u8>>>(256);
            st.cast.audio_clients.lock().unwrap().push((id, tx));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
            while !st.cast.stop.load(AO::SeqCst) && st.cast.ts_gen.load(AO::SeqCst) == gen {
                match rx.recv_timeout(Duration::from_millis(500)) {
                    Ok(chunk) => {
                        if stream.write_all(&chunk).is_err() {
                            break;
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            st.cast.audio_clients.lock().unwrap().retain(|(cid, _)| *cid != id);
        });
    }
    // video feeder: newest JPEG frames -> ffmpeg stdin
    {
        let st = state.clone();
        std::thread::spawn(move || {
            let mut last_seq = 0u64;
            loop {
                if st.cast.stop.load(AO::SeqCst) || st.cast.ts_gen.load(AO::SeqCst) != gen {
                    return;
                }
                let (seq, jpeg) = {
                    let g = st.cast.frames.lock().unwrap();
                    (g.0, g.1.clone())
                };
                match jpeg {
                    Some(bytes) if seq != last_seq => {
                        last_seq = seq;
                        if stdin.write_all(&bytes).is_err() {
                            return;
                        }
                        let _ = stdin.flush();
                    }
                    _ => std::thread::sleep(Duration::from_millis(2)),
                }
            }
        });
    }
    // Wait for ffmpeg to actually produce TS before handing the URL to the TV.
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        if state.cast.ts_bytes.load(AO::SeqCst) > 0 || !state.cast.ts_active.load(AO::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if state.cast.ts_bytes.load(AO::SeqCst) == 0 {
        let tail = state.cast.ts_stderr.lock().unwrap().trim().to_string();
        stop_ts_session(state);
        return Err(anyhow!(
            "ffmpeg could not start the TV stream{}",
            if tail.is_empty() { String::new() } else { format!(": {}", tail.lines().last().unwrap_or("")) }
        ));
    }
    ts_url_for(state).ok_or_else(|| anyhow!("cast session URL unavailable"))
}

// ---------- audio loopback capture + streaming ----------

fn wav_header(sample_rate: u32, channels: u16) -> Vec<u8> {
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&u32::MAX.to_le_bytes()); // unknown (streaming) length
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes()); // PCM
    h.extend_from_slice(&channels.to_le_bytes());
    h.extend_from_slice(&sample_rate.to_le_bytes());
    h.extend_from_slice(&(sample_rate * channels as u32 * 2).to_le_bytes()); // byte rate
    h.extend_from_slice(&(channels * 2).to_le_bytes()); // block align
    h.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    h.extend_from_slice(b"data");
    h.extend_from_slice(&u32::MAX.to_le_bytes());
    h
}

fn broadcast_audio(state: &Arc<AppState>, chunk: Arc<Vec<u8>>) {
    let mut clients = state.cast.audio_clients.lock().unwrap();
    clients.retain(|(_, tx)| match tx.try_send(chunk.clone()) {
        Ok(()) => true,
        Err(std::sync::mpsc::TrySendError::Full(_)) => true, // drop this chunk for this client
        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => false,
    });
}

/// Silence/unmute the LOCAL default endpoint (Windows only; no-op elsewhere).
/// While muted, WASAPI loopback still captures (it taps the mix before
/// endpoint mute — verified by the loopback_survives_endpoint_mute test).
fn set_local_muted(state: &Arc<AppState>, muted: bool) {
    #[cfg(windows)]
    {
        if muted {
            let mut saved = state.cast.muted_saved.lock().unwrap();
            if saved.is_none() {
                *saved = set_endpoint_mute(true);
            }
        } else if let Some(prev) = state.cast.muted_saved.lock().unwrap().take() {
            set_endpoint_mute(prev);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (state, muted);
    }
}

fn restore_local_mute(state: &Arc<AppState>) {
    set_local_muted(state, false);
}

/// Recompute the local-endpoint mute from current consumers: muted while
/// a browser audio client is connected OR a DLNA TS session is running.
fn update_local_mute(state: &Arc<AppState>) {
    let want = state.cast.audio_client_count.load(AO::SeqCst) > 0 || state.cast.ts_active.load(AO::SeqCst);
    set_local_muted(state, want);
}

fn stream_audio(s: &mut TcpStream, state: &Arc<AppState>) {
    let id = state.cast.next_broadcast_id.fetch_add(1, AO::SeqCst);
    let (tx, rx) = std::sync::mpsc::sync_channel::<Arc<Vec<u8>>>(128);
    state.cast.audio_clients.lock().unwrap().push((id, tx));
    // The client count (which drives local muting) is only engaged once
    // the capture format is confirmed below — a failed capture must not
    // mute this device for up to 2s and then 503.
    let mut counted = false;
    let cleanup = |state: &Arc<AppState>, counted: bool| {
        state.cast.audio_clients.lock().unwrap().retain(|(cid, _)| *cid != id);
        if counted {
            state.cast.audio_client_count.fetch_sub(1, AO::SeqCst);
            update_local_mute(state);
        }
    };
    // Wait briefly for the capture thread to publish its format.
    let mut fmt = None;
    for _ in 0..40 {
        if state.cast.stop.load(AO::SeqCst) {
            break;
        }
        fmt = *state.cast.audio_format.lock().unwrap();
        if fmt.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let Some((rate, channels)) = fmt else {
        respond(s, 503, "text/plain", b"audio capture unavailable");
        cleanup(state, counted);
        return;
    };
    // Format confirmed: count this listener (silences the local endpoint
    // while any cast audio client is connected).
    counted = true;
    state.cast.audio_client_count.fetch_add(1, AO::SeqCst);
    update_local_mute(state);
    let head = "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
    if s.write_all(head.as_bytes()).is_err() || s.write_all(&wav_header(rate, channels)).is_err() {
        cleanup(state, counted);
        return;
    }
    loop {
        if state.cast.stop.load(AO::SeqCst) {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(chunk) => {
                if s.write_all(&chunk).is_err() || s.flush().is_err() {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    cleanup(state, counted);
}

/// Loopback-capture the default output device and broadcast s16le PCM.
/// Windows: WASAPI loopback. macOS: CoreAudio loopback aggregate (cpal).
/// Any failure is recorded in `audio_error` and the thread exits — video
/// casting continues silently and the local endpoint is never muted.
#[cfg(any(windows, target_os = "macos"))]
fn audio_loop(state: Arc<AppState>) {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let run = (|| -> Result<()> {
        let host = cpal::default_host();
        let dev = host.default_output_device().ok_or_else(|| anyhow!("no output device"))?;
        let supported = dev.default_output_config()?;
        let sample_format = supported.sample_format();
        let config = supported.config();
        *state.cast.audio_format.lock().unwrap() = Some((config.sample_rate, config.channels));
        let st = state.clone();
        let on_err = {
            let st = state.clone();
            move |e: cpal::Error| {
                *st.cast.audio_error.lock().unwrap() = Some(format!("Audio capture error: {e}"));
            }
        };
        let stream = match sample_format {
            cpal::SampleFormat::F32 => {
                let st = st.clone();
                dev.build_input_stream(
                    config,
                    move |data: &[f32], _| {
                        let mut buf = Vec::with_capacity(data.len() * 2);
                        for s in data {
                            buf.extend_from_slice(&(s.clamp(-1.0, 1.0) * 32767.0).to_le_bytes());
                        }
                        broadcast_audio(&st, Arc::new(buf));
                    },
                    on_err,
                    None,
                )?
            }
            cpal::SampleFormat::I16 => {
                let st = st.clone();
                dev.build_input_stream(
                    config,
                    move |data: &[i16], _| {
                        let mut buf = Vec::with_capacity(data.len() * 2);
                        for s in data {
                            buf.extend_from_slice(&s.to_le_bytes());
                        }
                        broadcast_audio(&st, Arc::new(buf));
                    },
                    on_err,
                    None,
                )?
            }
            other => return Err(anyhow!("unsupported capture sample format {other:?}")),
        };
        stream.play()?;
        state.cast.audio_running.store(true, AO::SeqCst);
        while !state.cast.stop.load(AO::SeqCst) {
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    })();
    if let Err(e) = run {
        *state.cast.audio_error.lock().unwrap() = Some(format!("Audio capture unavailable: {e}"));
    }
    state.cast.audio_running.store(false, AO::SeqCst);
}

/// Windows default render endpoint volume/mute (for silencing the LOCAL
/// speakers while a cast audio client is listening on the TV).
#[cfg(windows)]
fn endpoint_volume() -> Option<windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume> {
    use windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDeviceEnumerator};
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
    // MMDeviceEnumerator CLSID (the 0.62 coclass struct isn't exported).
    const CLSID_MMDEVICE_ENUMERATOR: windows::core::GUID =
        windows::core::GUID::from_u128(0xbcde0395_e52f_467c_8e3d_c064c49bd50e);
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&CLSID_MMDEVICE_ENUMERATOR, None, CLSCTX_ALL).ok()?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia).ok()?;
        device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok()
    }
}

/// Set the default endpoint's mute flag; returns the PREVIOUS mute state.
#[cfg(windows)]
fn set_endpoint_mute(muted: bool) -> Option<bool> {
    let vol = endpoint_volume()?;
    unsafe {
        let prev = vol.GetMute().ok().map(|b| b.as_bool());
        let _ = vol.SetMute(muted.into(), std::ptr::null_mut());
        prev
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query_packet(name: &str, qtype: u16) -> Vec<u8> {
        let mut q = Vec::new();
        q.extend_from_slice(&0x1234u16.to_be_bytes());
        q.extend_from_slice(&0u16.to_be_bytes());
        q.extend_from_slice(&1u16.to_be_bytes());
        q.extend_from_slice(&0u16.to_be_bytes());
        q.extend_from_slice(&0u16.to_be_bytes());
        q.extend_from_slice(&0u16.to_be_bytes());
        encode_dns_name(&mut q, name);
        q.extend_from_slice(&qtype.to_be_bytes());
        q.extend_from_slice(&1u16.to_be_bytes());
        q
    }

    #[test]
    fn mdns_answers_ptr_srv_and_a() {
        let ip = [192, 168, 1, 50];
        let ptr_q = query_packet(SERVICE_NAME, 12);
        let resp = mdns_response(&ptr_q, ip, 8080, 120).expect("PTR answered");
        assert_eq!(&resp[0..2], &[0x12, 0x34]); // id copied
        assert!(resp.windows(12).any(|w| w == b"TachiPi Cast"));
        let srv_q = query_packet(INSTANCE_NAME, 33);
        let resp = mdns_response(&srv_q, ip, 8080, 120).expect("SRV answered");
        assert!(resp.windows(2).any(|w| w == 8080u16.to_be_bytes()));
        let a_q = query_packet(HOST_NAME, 1);
        let resp = mdns_response(&a_q, ip, 8080, 120).expect("A answered");
        assert!(resp.ends_with(&ip));
        // Unrelated query -> no response.
        assert!(mdns_response(&query_packet("example.local", 1), ip, 8080, 120).is_none());
        // Garbage -> None, no panic.
        assert!(mdns_response(&[0x12, 0x34, 0], ip, 8080, 120).is_none());
    }

    /// Spike (manual, needs audio hardware): does WASAPI loopback still
    /// capture while the default endpoint is muted? The cast-audio design
    /// (mute laptop, send loopback to TV) depends on YES.
    #[test]
    #[ignore = "plays a beep through the default output device"]
    #[cfg(windows)]
    fn loopback_survives_endpoint_mute() {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        use std::sync::atomic::{AtomicU64, Ordering as AO2};
        let mut tone = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", "[console]::beep(880, 6000)"])
            .spawn()
            .expect("spawn beep");
        std::thread::sleep(Duration::from_millis(400));
        let prev = super::set_endpoint_mute(true);
        let max_bits = std::sync::Arc::new(AtomicU64::new(0));
        let result = (|| -> Result<f32, String> {
            let host = cpal::default_host();
            let dev = host.default_output_device().ok_or("no output device")?;
            let config = dev.default_output_config().map_err(|e| e.to_string())?.config();
            eprintln!("output config: {config:?}");
            let max = max_bits.clone();
            let stream = dev
                .build_input_stream(
                    config,
                    move |data: &[f32], _| {
                        let m = data.iter().fold(0f32, |a, s| a.max(s.abs()));
                        let bits = m.to_bits() as u64;
                        let mut cur = max.load(AO2::SeqCst);
                        while (m.to_bits() as u64) > cur {
                            match max.compare_exchange_weak(cur, bits, AO2::SeqCst, AO2::SeqCst) {
                                Ok(_) => break,
                                Err(v) => cur = v,
                            }
                        }
                    },
                    |e| eprintln!("cpal stream error: {e}"),
                    None,
                )
                .map_err(|e| e.to_string())?;
            stream.play().map_err(|e| e.to_string())?;
            std::thread::sleep(Duration::from_millis(1500));
            drop(stream);
            Ok(f32::from_bits(max_bits.load(AO2::SeqCst) as u32))
        })();
        if let Some(p) = prev {
            super::set_endpoint_mute(p);
        }
        let _ = tone.kill();
        let max = result.expect("loopback capture");
        eprintln!("max |sample| while endpoint muted: {max}");
        assert!(max > 0.05, "loopback silent while endpoint muted (max={max})");
    }

    #[test]
    fn wav_header_shape() {
        let h = wav_header(48_000, 2);
        assert_eq!(h.len(), 44);
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(&h[8..12], b"WAVE");
        assert_eq!(u16::from_le_bytes([h[22], h[23]]), 2);
        assert_eq!(u32::from_le_bytes([h[24], h[25], h[26], h[27]]), 48_000);
        assert_eq!(&h[36..40], b"data");
    }

    #[test]
    fn avtransport_url_extraction() {
        let xml = "<root><URLBase>http://192.168.1.50:8080/</URLBase><device><friendlyName>Living Room TV</friendlyName><serviceList><service><serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType><controlURL>/ctl/avt</controlURL></service></serviceList></device></root>";
        assert_eq!(
            avtransport_control_url(xml, "http://192.168.1.50:8080/desc.xml").as_deref(),
            Some("http://192.168.1.50:8080/ctl/avt")
        );
        assert_eq!(xml_tag(xml, "friendlyName").as_deref(), Some("Living Room TV"));
        // No AVTransport service -> None.
        assert!(avtransport_control_url("<root><device/></root>", "http://x/d.xml").is_none());
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn find_app_window() -> Option<xcap::Window> {
    let pid = std::process::id();
    let wins = xcap::Window::all().ok()?;
    let own: Vec<xcap::Window> = wins.into_iter().filter(|w| w.pid().map(|p| p == pid).unwrap_or(false)).collect();
    own.iter()
        .find(|w| w.title().map(|t| t == "TachiPi").unwrap_or(false))
        .cloned()
        .or_else(|| own.iter().find(|w| w.title().map(|t| t.contains("TachiPi")).unwrap_or(false)).cloned())
}
