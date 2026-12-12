//! Anime playback via a pinned mpv build downloaded ONLY through the
//! in-app Install button (like Suwayomi/Syncthing — nothing bundled).
//! Windows: embedded via `--wid` child HWND. Other platforms: own window,
//! still driven over IPC. Drive mpv with JSON IPC over a named pipe
//! (Windows) / unix socket; emit `player-changed` events to the frontend.
use anyhow::{anyhow, Result};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Pinned mpv (official first-party CI build, `git-release` tag rolling).
#[allow(dead_code)]
pub const MPV_VERSION: &str = "v0.42.0-dev-g97f1d5071-47133079861";
const MPV_SHA_WIN64: &str = "14db374263824eb7dd3a3e475750d70cb715f7b91c1f9005a882b6246fae3305";
/// Pinned ffmpeg (BtbN `latest` tag build; rolling — SHA verified at install).
pub const FFMPEG_SHA_WIN64: &str = "57a5e49acc6388a2316baeef5ff964c9145e917c71cdc652802b2dec0038f5f0";
pub const FFMPEG_ASSET_WIN64: &str = "ffmpeg-master-latest-win64-gpl.zip";

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    NotInstalled,
    Installing { msg: String, frac: f32 },
    Ready,
    Failed(String),
}

fn set(s: &Arc<Mutex<Status>>, v: Status) {
    *s.lock().unwrap() = v;
}

pub struct PlayerManager {
    pub status: Arc<Mutex<Status>>,
    child: Arc<Mutex<Option<Child>>>,
    root: PathBuf,
    ipc_name: Arc<Mutex<String>>,
    stop_requested: Arc<AtomicBool>,
}

impl PlayerManager {
    pub fn new() -> Self {
        let root = dirs::data_dir().unwrap_or_else(|| ".".into()).join("TachiPi");
        Self::with_root(root)
    }
    pub fn with_root(root: PathBuf) -> Self {
        let m = Self {
            status: Arc::new(Mutex::new(Status::NotInstalled)),
            child: Arc::new(Mutex::new(None)),
            root,
            ipc_name: Arc::new(Mutex::new(String::new())),
            stop_requested: Arc::new(AtomicBool::new(false)),
        };
        if m.installed() {
            *m.status.lock().unwrap() = Status::Ready;
        }
        m
    }
    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }
    pub fn install_dir(&self) -> PathBuf {
        self.root.join("player")
    }
    pub fn log_path(&self) -> PathBuf {
        self.root.join("player.log")
    }
    pub fn mpv_binary(&self) -> Option<PathBuf> {
        let name = if cfg!(windows) { "mpv.exe" } else { "mpv" };
        let d = self.install_dir();
        for cand in [d.join(name), d.join("mpv").join(name)] {
            if cand.exists() {
                return Some(cand);
            }
        }
        if let Ok(rd) = fs::read_dir(&d) {
            for e in rd.flatten() {
                let p = e.path().join(name);
                if p.exists() {
                    return Some(p);
                }
            }
        }
        None
    }
    pub fn ffmpeg_binary(&self) -> Option<PathBuf> {
        let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
        let d = self.install_dir();
        for cand in [d.join(name), d.join("ffmpeg").join("bin").join(name), d.join("bin").join(name)] {
            if cand.exists() {
                return Some(cand);
            }
        }
        if let Ok(rd) = fs::read_dir(&d) {
            for e in rd.flatten() {
                for cand in [e.path().join("bin").join(name), e.path().join(name)] {
                    if cand.exists() {
                        return Some(cand);
                    }
                }
            }
        }
        None
    }
    pub fn installed(&self) -> bool {
        self.mpv_binary().is_some()
    }

    pub fn install(&self) {
        if matches!(self.status(), Status::Installing { .. }) {
            return;
        }
        set(&self.status, Status::Installing { msg: "Preparing…".into(), frac: 0.0 });
        let (status, root) = (self.status.clone(), self.root.clone());
        std::thread::spawn(move || match do_install(&root, &status) {
            Ok(()) => set(&status, Status::Ready),
            Err(e) => {
                let _ = fs::remove_dir_all(root.join("player"));
                set(&status, Status::Failed(format!("Install failed: {e}")));
            }
        });
    }

    pub fn stop_process(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    pub fn ipc_name(&self) -> String {
        self.ipc_name.lock().unwrap().clone()
    }
    fn set_ipc(&self, v: String) {
        *self.ipc_name.lock().unwrap() = v;
    }
}

fn mpv_asset() -> Result<(&'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok((
            "mpv-v0.42.0-dev-g97f1d5071-47133079861-x86_64-pc-windows-msvc.zip",
            MPV_SHA_WIN64,
        )),
        (o, a) => Err(anyhow!(
            "the pinned mpv player build is Windows x64 only for now ({o}/{a}); anime playback is unavailable on this platform"
        )),
    }
}

fn download(url: &str, dest: &Path, status: &Arc<Mutex<Status>>, lo: f32, hi: f32) -> Result<()> {
    let client = reqwest::blocking::Client::builder().connect_timeout(Duration::from_secs(30)).timeout(None).user_agent("TachiPi/0.1").build()?;
    let mut resp = client.get(url).send()?.error_for_status()?;
    let total = resp.content_length().unwrap_or(0);
    let mut f = File::create(dest)?;
    let mut buf = vec![0u8; 256 * 1024];
    let (mut done, mut last) = (0u64, Instant::now());
    loop {
        let n = resp.read(&mut buf)?;
        if n == 0 {
            break;
        }
        f.write_all(&buf[..n])?;
        done += n as u64;
        if last.elapsed() > Duration::from_millis(250) {
            last = Instant::now();
            let frac = if total > 0 { lo + (hi - lo) * (done as f32 / total as f32) } else { lo };
            set(status, Status::Installing { msg: format!("Downloading… {} / {} MB", done >> 20, total >> 20), frac });
        }
    }
    if total > 0 && done < total {
        return Err(anyhow!("download was cut short"));
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path)?;
    Ok(crate::sha256::hex(&bytes))
}

fn unpack_zip(archive: &Path, tmp: &Path) -> Result<()> {
    fs::create_dir_all(tmp)?;
    let mut ar = zip::ZipArchive::new(File::open(archive)?)?;
    let n = ar.len();
    for i in 0..n {
        let mut f = ar.by_index(i)?;
        let Some(rel) = f.enclosed_name() else { continue };
        let out = tmp.join(rel);
        if f.is_dir() {
            fs::create_dir_all(&out)?;
        } else {
            if let Some(p) = out.parent() {
                fs::create_dir_all(p)?;
            }
            std::io::copy(&mut f, &mut File::create(&out)?)?;
        }
        let _ = n;
    }
    Ok(())
}

fn do_install(root: &Path, status: &Arc<Mutex<Status>>) -> Result<()> {
    let (mpv_file, mpv_sha) = mpv_asset()?;
    let mpv_url = std::env::var("TACHIPI_MPV_URL").unwrap_or_else(|_| {
        format!("https://github.com/mpv-player/mpv/releases/download/git-release/{mpv_file}")
    });
    let ffmpeg_url = std::env::var("TACHIPI_FFMPEG_URL")
        .unwrap_or_else(|_| format!("https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/{FFMPEG_ASSET_WIN64}"));
    fs::create_dir_all(root)?;
    let install = root.join("player");
    let tmp = root.join("player-tmp");
    let _ = fs::remove_dir_all(&tmp);
    let _ = fs::remove_dir_all(&install);
    fs::create_dir_all(&tmp)?;
    fs::create_dir_all(&install)?;

    // mpv (pinned, SHA-256 verified)
    let mpv_zip = tmp.join("mpv.zip");
    download(&mpv_url, &mpv_zip, status, 0.0, 0.35)?;
    if sha256_file(&mpv_zip)? != mpv_sha {
        return Err(anyhow!("downloaded mpv package failed its SHA-256 check — please try again"));
    }
    set(status, Status::Installing { msg: "Unpacking mpv…".into(), frac: 0.35 });
    let mpv_tmp = tmp.join("mpv");
    unpack_zip(&mpv_zip, &mpv_tmp)?;
    // flatten single top folder if present
    let mpv_top = single_top(&mpv_tmp);
    let mpv_name = if cfg!(windows) { "mpv.exe" } else { "mpv" };
    for name in [mpv_name, "mpv.com"] {
        let src = find_file(&mpv_top, name).unwrap_or_else(|| mpv_top.join(name));
        if src.exists() {
            let _ = fs::copy(&src, install.join(name));
        }
    }
    if !install.join(mpv_name).exists() {
        return Err(anyhow!("the downloaded mpv package has an unexpected layout"));
    }

    // ffmpeg (SHA-256 verified when the pin matches this platform build)
    set(status, Status::Installing { msg: "Downloading ffmpeg…".into(), frac: 0.45 });
    let ff_zip = tmp.join("ffmpeg.zip");
    download(&ffmpeg_url, &ff_zip, status, 0.45, 0.9)?;
    let got = sha256_file(&ff_zip)?;
    if cfg!(all(windows, target_arch = "x86_64")) && got != FFMPEG_SHA_WIN64 {
        return Err(anyhow!("downloaded ffmpeg package failed its SHA-256 check — please try again"));
    }
    set(status, Status::Installing { msg: "Unpacking ffmpeg…".into(), frac: 0.92 });
    let ff_tmp = tmp.join("ffmpeg");
    unpack_zip(&ff_zip, &ff_tmp)?;
    let ff_top = single_top(&ff_tmp);
    let ff_name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    if let Some(src) = find_file(&ff_top, ff_name) {
        let dest = install.join("ffmpeg").join("bin").join(ff_name);
        if let Some(p) = dest.parent() {
            let _ = fs::create_dir_all(p);
        }
        let _ = fs::copy(&src, &dest);
    }
    let _ = fs::remove_dir_all(&tmp);
    set(status, Status::Installing { msg: "Almost done…".into(), frac: 1.0 });
    Ok(())
}

fn single_top(dir: &Path) -> PathBuf {
    if let Ok(rd) = fs::read_dir(dir) {
        let entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        if entries.len() == 1 && entries[0].is_dir() {
            return entries[0].clone();
        }
    }
    dir.to_path_buf()
}

fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let direct = dir.join(name);
    if direct.exists() {
        return Some(direct);
    }
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if let Some(f) = find_file(&p, name) {
                    return Some(f);
                }
            }
        }
    }
    None
}


// ---------- mpv process control (JSON IPC) ----------

impl PlayerManager {
    /// Spawn mpv embedded in `parent_hwnd` (Windows) or as its own window.
    /// `mpv_args` are extension-supplied (Aniyomi `Video.mpvArgs`) — callers
    /// must pass them through `source::filter_mpv_args` first. `sub_tracks` /
    /// `audio_tracks` are external track URLs added on load.
    pub fn open(&self, url: &str, headers: &[(String, String)], mpv_args: &[(String, String)], sub_tracks: &[String], audio_tracks: &[String], start_secs: f64, parent_hwnd: Option<isize>, bounds: Option<(i32, i32, i32, i32)>) -> Result<()> {
        let bin = self.mpv_binary().ok_or_else(|| anyhow!("mpv player is not installed — install it from Settings → Anime"))?;
        self.stop_process();
        self.stop_requested.store(false, Ordering::SeqCst);
        let ipc = ipc_address();
        self.set_ipc(ipc.clone());
        if let Some(p) = self.log_path().parent() {
            let _ = fs::create_dir_all(p);
        }
        let log = File::create(self.log_path()).ok();
        let mut cmd = Command::new(&bin);
        cmd.arg("--idle=yes")
            .arg("--keep-open=yes")
            .arg("--no-config")
            .arg(format!("--input-ipc-server={ipc}"));
        if let Some((x, y, w, h)) = bounds {
            cmd.arg(format!("--geometry={w}x{h}+{x}+{y}"));
        }
        if let Some(hwnd) = parent_hwnd {
            if hwnd != 0 {
                cmd.arg(format!("--wid={hwnd}"));
            }
        }
        if !headers.is_empty() {
            let joined = headers.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join(",");
            cmd.arg(format!("--http-header-fields={joined}"));
        }
        // Extension mpv options (pre-filtered): `--key=value` before the URL.
        for (k, v) in mpv_args {
            let k = k.trim().trim_start_matches('-');
            if k.is_empty() {
                continue;
            }
            if v.is_empty() {
                cmd.arg(format!("--{k}"));
            } else {
                cmd.arg(format!("--{k}={v}"));
            }
        }
        for u in sub_tracks {
            if !u.trim().is_empty() {
                cmd.arg(format!("--sub-add={u}"));
            }
        }
        for u in audio_tracks {
            if !u.trim().is_empty() {
                cmd.arg(format!("--audio-files={u}"));
            }
        }
        if start_secs > 0.5 {
            cmd.arg(format!("--start={:.1}", start_secs));
        }
        cmd.arg(url);
        cmd.stdin(Stdio::null());
        if let Some(f) = log {
            let err = f.try_clone().unwrap_or_else(|_| File::create("nul").unwrap());
            cmd.stdout(Stdio::from(f)).stderr(Stdio::from(err));
        } else {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let child = cmd.spawn()?;
        *self.child.lock().unwrap() = Some(child);
        Ok(())
    }

    pub fn command(&self, cmd: &[serde_json::Value]) -> Result<()> {
        let ipc = self.ipc_name();
        if ipc.is_empty() {
            return Err(anyhow!("player is not running"));
        }
        ipc_send(&ipc, cmd)
    }

    pub fn pause_toggle(&self) -> Result<()> {
        self.command(&[serde_json::json!("cycle"), serde_json::json!("pause")])
    }
    #[allow(dead_code)]
    pub fn set_paused(&self, paused: bool) -> Result<()> {
        self.command(&[serde_json::json!("set_property"), serde_json::json!("pause"), serde_json::json!(paused)])
    }
    pub fn seek(&self, secs: f64) -> Result<()> {
        self.command(&[serde_json::json!("seek"), serde_json::json!(secs), serde_json::json!("absolute")])
    }
    #[allow(dead_code)]
    pub fn seek_relative(&self, delta: f64) -> Result<()> {
        self.command(&[serde_json::json!("seek"), serde_json::json!(delta), serde_json::json!("relative")])
    }
    pub fn set_volume(&self, vol: i64) -> Result<()> {
        self.command(&[serde_json::json!("set_property"), serde_json::json!("volume"), serde_json::json!(vol.clamp(0, 130))])
    }
    pub fn set_track(&self, kind: &str, track_id: i64) -> Result<()> {
        let prop = match kind {
            "sub" => "sid",
            "audio" => "aid",
            _ => return Err(anyhow!("unknown track kind")),
        };
        self.command(&[serde_json::json!("set_property"), serde_json::json!(prop), serde_json::json!(track_id)])
    }
}

#[cfg(windows)]
fn ipc_address() -> String {
    format!(r"\\.\pipe\tachipi-mpv-{}", std::process::id())
}
#[cfg(not(windows))]
fn ipc_address() -> String {
    let dir = dirs::runtime_dir().unwrap_or_else(std::env::temp_dir);
    dir.join(format!("tachipi-mpv-{}.sock", std::process::id())).to_string_lossy().to_string()
}

#[cfg(windows)]
fn ipc_send(ipc: &str, cmd: &[serde_json::Value]) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut f = fs::OpenOptions::new().write(true).custom_flags(0x4000_0000).open(ipc)?;
    let line = serde_json::json!({ "command": cmd }).to_string();
    f.write_all(line.as_bytes())?;
    f.write_all(b"\n")?;
    f.flush()?;
    Ok(())
}

#[cfg(not(windows))]
fn ipc_send(ipc: &str, cmd: &[serde_json::Value]) -> Result<()> {
    use std::os::unix::net::UnixStream;
    let mut s = UnixStream::connect(ipc)?;
    let line = serde_json::json!({ "command": cmd }).to_string();
    s.write_all(line.as_bytes())?;
    s.write_all(b"\n")?;
    s.flush()?;
    Ok(())
}


/// Observe mpv properties on a worker thread; `on_event` receives raw IPC
/// event objects (already filtered to events/property changes).
pub fn spawn_observer<F>(mgr: std::sync::Weak<PlayerManager>, mut on_event: F)
where
    F: FnMut(serde_json::Value) + Send + 'static,
{
    std::thread::spawn(move || {
        let Some(mgr) = mgr.upgrade() else { return };
        let mut stream: Option<Box<dyn Read + Send>> = None;
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(15) {
            if mgr.stop_requested.load(Ordering::SeqCst) {
                return;
            }
            match connect_ipc(&mgr.ipc_name()) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
            }
        }
        let Some(stream) = stream else { return };
        let _ = mgr.command(&[serde_json::json!("observe_property"), serde_json::json!(1), serde_json::json!("time-pos")]);
        let _ = mgr.command(&[serde_json::json!("observe_property"), serde_json::json!(2), serde_json::json!("duration")]);
        let _ = mgr.command(&[serde_json::json!("observe_property"), serde_json::json!(3), serde_json::json!("pause")]);
        let _ = mgr.command(&[serde_json::json!("observe_property"), serde_json::json!(4), serde_json::json!("track-list")]);
        let _ = mgr.command(&[serde_json::json!("observe_property"), serde_json::json!(5), serde_json::json!("eof-reached")]);
        let reader = BufReader::new(stream);
        for line in reader.lines() {
            if mgr.stop_requested.load(Ordering::SeqCst) {
                break;
            }
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                if v.get("event").is_some() || v.get("name").is_some() {
                    on_event(v);
                }
            }
        }
    });
}

#[cfg(windows)]
fn connect_ipc(ipc: &str) -> Result<Box<dyn Read + Send>> {
    use std::os::windows::fs::OpenOptionsExt;
    let f = fs::OpenOptions::new().read(true).write(true).custom_flags(0x4000_0000).open(ipc)?;
    Ok(Box::new(f))
}
#[cfg(not(windows))]
fn connect_ipc(ipc: &str) -> Result<Box<dyn Read + Send>> {
    use std::os::unix::net::UnixStream;
    Ok(Box::new(UnixStream::connect(ipc)?))
}
