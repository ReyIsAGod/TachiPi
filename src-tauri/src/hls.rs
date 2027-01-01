//! Parallel HLS segment downloader. Segments, keys and init files are fetched
//! into a local folder with a rewritten playlist, which ffmpeg then muxes
//! (and decrypts) from disk. Anything unusual returns Ok(None) so the caller
//! can let ffmpeg read the stream itself.
use anyhow::{anyhow, Result};
use reqwest::blocking::{Client, Response};
use reqwest::Url;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::Mutex;
use std::time::Duration;

/// Ceiling on simultaneous requests per episode. Halved when the server
/// throttles, then raised again one at a time.
pub const MAX_CONNECTIONS: usize = 64;
const TRIES: u32 = 6;

pub struct Counters<'a> {
    pub cancel: &'a AtomicBool,
    pub bytes_done: &'a AtomicU64,
    pub bytes_total: &'a AtomicU64,
    /// Percent, held below 100 until the mux finishes.
    pub percent: &'a AtomicUsize,
}

struct Item {
    url: Url,
    file: String,
    /// Line of the rewritten playlist that names this file.
    line: usize,
    segment: bool,
}

fn get(client: &Client, url: &Url, headers: &[(String, String)]) -> reqwest::Result<Response> {
    let mut req = client.get(url.clone());
    for (k, v) in headers {
        if !k.trim().is_empty() {
            req = req.header(k.as_str(), v.as_str());
        }
    }
    // Same WebView-captured cookies as the streaming proxy, for
    // episode downloads of login/CF-gated anime hosts.
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("cookie")) {
        if let Some(cookie) = crate::webview::cookies_for_url(url.as_str()) {
            req = req.header("Cookie", cookie);
        }
    }
    req.send()
}

/// The playlist text and its final URL, or None if this isn't a playlist
/// (only the first bytes of a plain video file are read).
fn playlist(client: &Client, url: &Url, headers: &[(String, String)]) -> Result<Option<(String, Url)>> {
    let mut resp = get(client, url, headers)?.error_for_status()?;
    let base = resp.url().clone();
    let mut head = Vec::new();
    (&mut resp).take(10).read_to_end(&mut head)?;
    if !String::from_utf8_lossy(&head).trim_start_matches('\u{feff}').starts_with("#EXTM3U") {
        return Ok(None);
    }
    resp.take(16 << 20).read_to_end(&mut head)?;
    Ok(Some((String::from_utf8_lossy(&head).into_owned(), base)))
}

/// Highest-bandwidth variant of a master playlist. None when audio lives in
/// its own playlist, which is left to ffmpeg.
fn best_variant(text: &str) -> Option<String> {
    if text.lines().any(|l| l.starts_with("#EXT-X-MEDIA:") && l.contains("TYPE=AUDIO") && l.contains("URI=")) {
        return None;
    }
    let mut best: Option<(u64, String)> = None;
    let mut pending = None;
    for l in text.lines().map(str::trim) {
        if let Some(attrs) = l.strip_prefix("#EXT-X-STREAM-INF:") {
            let bw = attrs.split(',').find_map(|a| a.strip_prefix("BANDWIDTH=")).and_then(|v| v.parse().ok()).unwrap_or(0u64);
            pending = Some(bw);
        } else if !l.is_empty() && !l.starts_with('#') {
            if let Some(bw) = pending.take() {
                if best.as_ref().map_or(true, |b| bw > b.0) {
                    best = Some((bw, l.to_string()));
                }
            }
        }
    }
    best.map(|b| b.1)
}

/// Turns a media playlist into local lines plus the files to fetch.
fn plan(text: &str, base: &Url) -> Option<(Vec<String>, Vec<Item>)> {
    if !text.contains("#EXT-X-ENDLIST") || text.contains("#EXT-X-BYTERANGE") {
        return None;
    }
    let ext = if text.contains("#EXT-X-MAP") { "m4s" } else { "ts" };
    let (mut lines, mut items) = (Vec::new(), Vec::<Item>::new());
    for l in text.lines().map(str::trim) {
        let line = lines.len();
        if l.starts_with("#EXT-X-KEY") || l.starts_with("#EXT-X-MAP") {
            if l.contains("METHOD=NONE") {
                lines.push(l.to_string());
                continue;
            }
            if l.contains("BYTERANGE") || (l.contains("KEYFORMAT=") && !l.contains("\"identity\"")) {
                return None;
            }
            let start = l.find("URI=\"")? + 5;
            let end = start + l[start..].find('"')?;
            let url = base.join(&l[start..end]).ok()?;
            if !matches!(url.scheme(), "http" | "https") {
                return None;
            }
            let file = if l.starts_with("#EXT-X-KEY") { format!("key{line}.key") } else { format!("init{line}.mp4") };
            lines.push(format!("{}{file}{}", &l[..start], &l[end..]));
            items.push(Item { url, file, line, segment: false });
        } else if l.is_empty() || l.starts_with('#') {
            lines.push(l.to_string());
        } else {
            let url = base.join(l).ok()?;
            if !matches!(url.scheme(), "http" | "https") {
                return None;
            }
            let file = format!("seg{line:06}.{ext}");
            lines.push(file.clone());
            items.push(Item { url, file, line, segment: true });
        }
    }
    items.iter().any(|i| i.segment).then_some((lines, items))
}

enum Fail {
    Gone,
    Busy(u64),
    Other(String),
}

fn fetch_one(client: &Client, item: &Item, headers: &[(String, String)], dir: &Path, c: &Counters) -> std::result::Result<(), Fail> {
    let other = |e: &dyn std::fmt::Display| Fail::Other(e.to_string());
    let mut resp = get(client, &item.url, headers).map_err(|e| other(&e))?;
    match resp.status().as_u16() {
        404 | 410 => return Err(Fail::Gone),
        429 | 503 => {
            let secs = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()).unwrap_or(2u64);
            return Err(Fail::Busy(secs.clamp(1, 30)));
        }
        s if !(200..300).contains(&s) => return Err(Fail::Other(format!("HTTP {s}"))),
        _ => {}
    }
    let mut body = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let res = loop {
        if c.cancel.load(SeqCst) {
            break Err(Fail::Other("cancelled".into()));
        }
        match resp.read(&mut chunk) {
            Ok(0) if body.is_empty() => break Err(Fail::Other("empty response".into())),
            Ok(0) => break Ok(()),
            Ok(n) => {
                body.extend_from_slice(&chunk[..n]);
                c.bytes_done.fetch_add(n as u64, SeqCst);
            }
            Err(e) => break Err(other(&e)),
        }
    };
    let res = res.and_then(|()| {
        let part = dir.join(format!("{}.part", item.file));
        std::fs::File::create(&part)
            .and_then(|mut f| f.write_all(&body))
            .and_then(|()| std::fs::rename(&part, dir.join(&item.file)))
            .map_err(|e| other(&e))
    });
    if res.is_err() {
        // A retry fetches the whole file again, so don't count it twice.
        c.bytes_done.fetch_sub(body.len() as u64, SeqCst);
    }
    res
}

/// Downloads the stream at `url` into `dir`. Returns the local playlist, or
/// None when the stream isn't one this downloader handles. Files already in
/// `dir` from an interrupted run of the same playlist are kept.
pub fn prefetch(url: &str, headers: &[(String, String)], dir: &Path, c: &Counters) -> Result<Option<PathBuf>> {
    let Ok(mut url) = Url::parse(url) else { return Ok(None) };
    if !matches!(url.scheme(), "http" | "https") {
        return Ok(None);
    }
    let client = Client::builder().timeout(Duration::from_secs(120)).pool_max_idle_per_host(MAX_CONNECTIONS).build()?;
    let Some((mut text, mut base)) = playlist(&client, &url, headers)? else { return Ok(None) };
    if text.contains("#EXT-X-STREAM-INF") {
        let Some(v) = best_variant(&text) else { return Ok(None) };
        url = base.join(&v)?;
        let Some(next) = playlist(&client, &url, headers)? else { return Ok(None) };
        (text, base) = next;
    }
    let Some((mut lines, items)) = plan(&text, &base) else { return Ok(None) };

    // URLs often carry one-time tokens, so compare timings and tags, not URLs.
    let stamp: String = lines.iter().filter(|l| !l.starts_with("#EXT-X-KEY")).map(|l| format!("{l}\n")).collect();
    if std::fs::read_to_string(dir.join("stamp")).ok().as_deref() != Some(stamp.as_str()) {
        let _ = std::fs::remove_dir_all(dir);
    }
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join("stamp"), &stamp)?;

    let total = items.len();
    let mut have = 0;
    let todo: Vec<&Item> = items
        .iter()
        .filter(|i| match std::fs::metadata(dir.join(&i.file)) {
            Ok(m) => {
                have += 1;
                c.bytes_done.fetch_add(m.len(), SeqCst);
                false
            }
            Err(_) => true,
        })
        .collect();
    let done = AtomicUsize::new(have);
    let next = AtomicUsize::new(0);
    let limit = AtomicUsize::new(MAX_CONNECTIONS);
    let active = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let gone: Mutex<Vec<&Item>> = Mutex::new(Vec::new());
    let error: Mutex<Option<String>> = Mutex::new(None);
    let stop = || c.cancel.load(SeqCst) || failed.load(SeqCst);

    std::thread::scope(|s| {
        for _ in 0..MAX_CONNECTIONS.min(todo.len()) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, SeqCst);
                let Some(item) = todo.get(i).copied() else { break };
                let mut tries = 0;
                while !stop() {
                    if active.try_update(SeqCst, SeqCst, |a| (a < limit.load(SeqCst)).then_some(a + 1)).is_err() {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    let res = fetch_one(&client, item, headers, dir, c);
                    active.fetch_sub(1, SeqCst);
                    let wait = match res {
                        Ok(()) => {
                            let _ = limit.try_update(SeqCst, SeqCst, |l| (l < MAX_CONNECTIONS).then_some(l + 1));
                            let n = done.fetch_add(1, SeqCst) + 1;
                            c.percent.store((n * 99) / total, SeqCst);
                            c.bytes_total.store(c.bytes_done.load(SeqCst) / n as u64 * total as u64, SeqCst);
                            break;
                        }
                        Err(Fail::Busy(secs)) => {
                            let _ = limit.try_update(SeqCst, SeqCst, |l| Some((l / 2).max(2)));
                            tries += 1;
                            // Throttling gets far more patience than errors.
                            if tries >= TRIES * 5 {
                                *error.lock().unwrap() = Some("server kept throttling".into());
                                failed.store(true, SeqCst);
                            }
                            secs * 1000
                        }
                        Err(e) => {
                            tries += 1;
                            if tries >= TRIES {
                                match e {
                                    Fail::Gone if item.segment => gone.lock().unwrap().push(item),
                                    Fail::Gone => {
                                        *error.lock().unwrap() = Some(format!("{} not found", item.file));
                                        failed.store(true, SeqCst);
                                    }
                                    Fail::Other(m) => {
                                        *error.lock().unwrap() = Some(format!("{}: {m}", item.file));
                                        failed.store(true, SeqCst);
                                    }
                                    Fail::Busy(_) => {}
                                }
                                break;
                            }
                            500 * tries as u64
                        }
                    };
                    // Sleep in slices so pause/cancel stays responsive.
                    for _ in 0..wait / 100 {
                        if stop() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            });
        }
    });
    if c.cancel.load(SeqCst) {
        return Err(anyhow!("cancelled"));
    }
    if let Some(e) = error.into_inner().unwrap() {
        return Err(anyhow!(e));
    }
    // A few missing segments (dead ad slots) are skipped, as ffmpeg would.
    let gone = gone.into_inner().unwrap();
    if !gone.is_empty() {
        let segments = items.iter().filter(|i| i.segment).count();
        // Without an explicit IV, removing a segment breaks decryption.
        let implicit_iv = lines.iter().any(|l| l.starts_with("#EXT-X-KEY") && !l.contains("METHOD=NONE") && !l.contains("IV="));
        if implicit_iv || gone.len() * 50 > segments {
            return Err(anyhow!("{} of {segments} segments are missing", gone.len()));
        }
        for item in gone {
            lines[item.line].clear();
            // Drop its duration tag too.
            if let Some(j) = (0..item.line).rev().find(|j| lines[*j].starts_with("#EXTINF")) {
                lines[j].clear();
            }
        }
    }
    let out = dir.join("local.m3u8");
    std::fs::write(&out, lines.join("\n") + "\n")?;
    Ok(Some(out))
}
