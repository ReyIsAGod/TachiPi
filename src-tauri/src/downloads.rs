//! Chapter downloads, laid out exactly like TachiyomiJ2K so the folder can be synced with Android:
//!   <root>/<Source name (LANG)>/<manga title>/<[scanlator_]chapter name>/001.jpg   (or <chapter>.cbz)
use crate::source::{client, Source};
use anyhow::{anyhow, Result};
use std::io::BufRead as _BufRead;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AO};
use std::sync::Mutex;

pub const TMP_SUFFIX: &str = "_tmp";
const SEP: char = '\u{1}';

#[derive(Default)]
pub struct Progress {
    pub done: AtomicUsize,
    pub total: AtomicUsize,
    pub cancel: AtomicBool,
    /// Bytes fetched/written so far (all download kinds); the UI shows
    /// progress in MB from these, never as a percentage/count.
    pub bytes_done: std::sync::atomic::AtomicU64,
    /// Total bytes when known (sum of response Content-Lengths for pages,
    /// the HTML length for text); 0 = unknown (e.g. streamed video).
    pub bytes_total: std::sync::atomic::AtomicU64,
}

impl Progress {
    pub fn reset_bytes(&self) {
        self.bytes_done.store(0, AO::SeqCst);
        self.bytes_total.store(0, AO::SeqCst);
    }
}

/// "87.4 MB" / "87.4 / 312.0 MB" — the one format every download surface
/// (Downloads tab, series-page chapter rows) shows progress in.
pub fn format_mb_progress(done: u64, total: u64) -> String {
    let mb = |b: u64| b as f64 / 1_048_576.0;
    if total > 0 {
        format!("{:.1} / {:.1} MB", mb(done), mb(total))
    } else {
        format!("{:.1} MB", mb(done))
    }
}

/// Port of DiskUtil.buildValidFilename.
pub fn valid_filename(s: &str) -> String {
    let name = s.trim_matches(|c| c == '.' || c == ' ');
    if name.is_empty() {
        return "(invalid)".into();
    }
    let mut out = String::new();
    let (mut units, mut bytes) = (0usize, 0usize);
    for c in name.chars() {
        // Cap BOTH measures: Windows components max out at 255 UTF-16
        // units, Linux NAME_MAX is 255 BYTES — a 240-unit CJK/emoji name
        // is ~960 bytes and failed ENAMETOOLONG on Linux while working
        // on Windows (240 bytes of headroom for suffixes on both).
        let (u, b) = (c.len_utf16(), c.len_utf8());
        if units + u > 240 || bytes + b > 240 {
            break;
        }
        units += u;
        bytes += b;
        let bad = (c as u32) < 0x20 || matches!(c, '"' | '*' | '/' | ':' | '<' | '>' | '?' | '\\' | '|' | '\u{7f}');
        out.push(if bad { '_' } else { c });
    }
    // Windows reserved device names (CON/PRN/AUX/NUL/COM1-9/LPT1-9, stem
    // before any extension) cannot be created there at all, while
    // Linux/macOS accept them — an underscore prefix makes the same
    // title work identically on every OS.
    let stem = out.split('.').next().unwrap_or(&out).to_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9" | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9") {
        format!("_{out}")
    } else {
        out
    }
}

pub fn chapter_dir_name(scanlator: &str, name: &str, include_blank: bool) -> String {
    valid_filename(&if !scanlator.trim().is_empty() {
        format!("{scanlator}_{name}")
    } else {
        format!("{}{}", if include_blank { "_" } else { "" }, name)
    })
}

pub fn valid_chapter_names(scanlator: &str, name: &str) -> Vec<String> {
    let mut v = vec![chapter_dir_name(scanlator, name, false), chapter_dir_name(scanlator, name, true), valid_filename(name)];
    v.dedup();
    let mut seen = HashSet::new();
    v.retain(|x| seen.insert(x.clone()));
    v
}

pub fn manga_dir(root: &Path, source_dir: &str, title: &str) -> PathBuf {
    // Both components sanitized: source_dir is extension-supplied
    // ("Name (LANG)"), and an unsanitized '/' nested a level deeper on
    // every OS while '\' nested only on Windows.
    root.join(valid_filename(source_dir)).join(valid_filename(title))
}

pub fn ensure_root(root: &Path) -> Result<()> {
    std::fs::create_dir_all(root)?;
    let nm = root.join(".nomedia");
    if !nm.exists() {
        std::fs::File::create(nm)?;
    }
    Ok(())
}

/// Folder name of the Hidden section's downloads root. On Unix it is a
/// dot-folder (`.hidden`) so `ls`/Finder hide it by default; on Windows it
/// is plain `hidden` and hiding is done with the FILE_ATTRIBUTE_HIDDEN
/// attribute instead (see `hide_dir`).
#[cfg(unix)]
pub const HIDDEN_DIR_NAME: &str = ".hidden";
#[cfg(not(unix))]
pub const HIDDEN_DIR_NAME: &str = "hidden";

/// The Hidden section's downloads root: the sibling of the regular
/// downloads folder. `<dl_dir>` = `...\TachiPi\downloads` → `...\TachiPi\hidden`.
/// A downloads root with no parent component (a bare relative name) keeps
/// the hidden folder next to it as a relative `hidden`.
pub fn hidden_root_for(dl_root: &Path) -> PathBuf {
    match dl_root.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(HIDDEN_DIR_NAME),
        _ => PathBuf::from(HIDDEN_DIR_NAME),
    }
}

/// Pre-dot-folder name of the Hidden root (all platforms before the Unix
/// `.hidden` rename): used once at startup to migrate existing Unix
/// `hidden` folders.
#[cfg(unix)]
pub fn legacy_hidden_root_for(dl_root: &Path) -> PathBuf {
    match dl_root.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("hidden"),
        _ => PathBuf::from("hidden"),
    }
}

/// Marks a folder hidden at the OS level so casual browsing doesn't show
/// it (TachiPi itself reads/writes it normally). Windows: the hidden file
/// attribute. Unix: no attribute exists — hiding is by the `.hidden`
/// folder name, so this is a no-op there (custom-named roots keep the
/// user's chosen name).
#[cfg(windows)]
pub fn hide_dir(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{GetFileAttributesW, SetFileAttributesW, FILE_FLAGS_AND_ATTRIBUTES, FILE_ATTRIBUTE_HIDDEN};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let cur = GetFileAttributesW(PCWSTR(wide.as_ptr()));
        if cur != u32::MAX {
            let _ = SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(cur | FILE_ATTRIBUTE_HIDDEN.0));
        }
    }
}

#[cfg(not(windows))]
pub fn hide_dir(_path: &Path) {}

/// `ensure_root` for the Hidden section's root: creates it (with
/// `.nomedia`) and marks it hidden at the OS level.
pub fn ensure_hidden_root(root: &Path) -> Result<()> {
    ensure_root(root)?;
    hide_dir(root);
    Ok(())
}

/// Moves a directory tree into place at `dest`, merging when `dest`
/// already exists: entries already present in `dest` are replaced (a
/// same-named chapter folder in both partitions is the same chapter),
/// everything else is carried over. Tries a plain rename first; falls
/// back to a recursive copy+delete when the rename can't work (e.g. the
/// two partitions live on different drives). `from` is gone afterwards.
pub fn move_dir_merge(from: &Path, dest: &Path) -> Result<()> {
    if !from.exists() {
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if !dest.exists() {
        match std::fs::rename(from, dest) {
            Ok(()) => return Ok(()),
            Err(_) => {
                copy_dir_recursive(from, dest)?;
                std::fs::remove_dir_all(from)?;
                return Ok(());
            }
        }
    }
    // dest exists: merge entry by entry.
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        let target = dest.join(&name);
        if target.exists() {
            if target.is_dir() {
                let _ = std::fs::remove_dir_all(&target);
            } else {
                let _ = std::fs::remove_file(&target);
            }
        }
        match std::fs::rename(entry.path(), &target) {
            Ok(()) => {}
            Err(_) => {
                if entry.path().is_dir() {
                    copy_dir_recursive(&entry.path(), &target)?;
                    std::fs::remove_dir_all(entry.path())?;
                } else {
                    std::fs::copy(entry.path(), &target)?;
                    std::fs::remove_file(entry.path())?;
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(from);
    Ok(())
}

fn copy_dir_recursive(from: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = dest.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Move `tmp` into place at `dest`, replacing any previous copy.
/// Retries briefly: on Windows a just-finished chapter being previewed
/// (our own image server) or AV-scanned holds handles that make the
/// remove/rename fail transiently with "Access is denied" — POSIX
/// unlink semantics have no such race, so the retry is a no-op there.
fn replace_dir(tmp: &Path, dest: &Path) -> Result<()> {
    let mut last_err: Option<std::io::Error> = None;
    for attempt in 0..6 {
        let res = (|| -> std::io::Result<()> {
            if dest.exists() {
                std::fs::remove_dir_all(dest)?;
            }
            std::fs::rename(tmp, dest)
        })();
        match res {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 5 {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
        }
    }
    Err(anyhow!(
        "could not move the finished download into place: {}",
        last_err.map(|e| e.to_string()).as_deref().unwrap_or("unknown error")
    ))
}

/// File twin of `replace_dir` (e.g. the .cbz rename over an existing one).
fn replace_file(tmp: &Path, dest: &Path) -> Result<()> {
    let mut last_err: Option<std::io::Error> = None;
    for attempt in 0..6 {
        let res = (|| -> std::io::Result<()> {
            if dest.exists() {
                std::fs::remove_file(dest)?;
            }
            std::fs::rename(tmp, dest)
        })();
        match res {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 5 {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
        }
    }
    Err(anyhow!(
        "could not move the finished download into place: {}",
        last_err.map(|e| e.to_string()).as_deref().unwrap_or("unknown error")
    ))
}

fn listing(mdir: &Path) -> Vec<String> {
    std::fs::read_dir(mdir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default()
}

/// Lower-cased file name -> full path for every entry in `mdir`, from ONE
/// directory read. The series page used to re-list the whole series folder
/// (and re-lowercase every name) once per downloaded chapter via
/// `find_chapter` — O(chapters x folder entries) per `get_manga` call,
/// which is what made opening a heavily-downloaded series take seconds.
pub fn listing_map(mdir: &Path) -> std::collections::HashMap<String, PathBuf> {
    let mut map = std::collections::HashMap::new();
    if let Ok(rd) = std::fs::read_dir(mdir) {
        for e in rd.flatten() {
            map.insert(e.file_name().to_string_lossy().to_lowercase(), e.path());
        }
    }
    map
}

/// Existing chapter dir or .cbz (case-insensitive, like Tachiyomi's
/// findFile(.., true)) resolved against a pre-built `listing_map` — no
/// filesystem access.
pub fn find_chapter_in(map: &std::collections::HashMap<String, PathBuf>, scanlator: &str, name: &str) -> Option<PathBuf> {
    for n in valid_chapter_names(scanlator, name) {
        let lower = n.to_lowercase();
        if let Some(p) = map.get(&lower) {
            return Some(p.clone());
        }
        if let Some(p) = map.get(&format!("{lower}.cbz")) {
            return Some(p.clone());
        }
    }
    None
}

/// Existing chapter dir or .cbz (case-insensitive, like Tachiyomi's findFile(.., true)).
pub fn find_chapter(mdir: &Path, scanlator: &str, name: &str) -> Option<PathBuf> {
    find_chapter_in(&listing_map(mdir), scanlator, name)
}

/// Which of the given (id, scanlator, name) chapters exist on disk, mapped
/// to their paths. One directory read for all.
pub fn downloaded_map(mdir: &Path, chapters: &[(i64, String, String)]) -> std::collections::HashMap<i64, PathBuf> {
    let map = listing_map(mdir);
    chapters
        .iter()
        .filter_map(|(id, s, n)| find_chapter_in(&map, s, n).map(|p| (*id, p)))
        .collect()
}

/// Which of the given (id, scanlator, name) chapters exist on disk. One directory read for all.
pub fn downloaded_set(mdir: &Path, chapters: &[(i64, String, String)]) -> HashSet<i64> {
    downloaded_map(mdir, chapters).into_keys().collect()
}

// ---------- text (light novel) + video (anime) chapter files ----------

pub const TEXT_FILE: &str = "chapter.html";
pub const VIDEO_EXTS: &[&str] = &["mkv", "mp4", "webm", "avi", "mov", "m4v"];

fn is_video_file(name: &str) -> bool {
    let l = name.to_lowercase();
    !l.ends_with(".part") && VIDEO_EXTS.iter().any(|e| l.ends_with(&format!(".{e}")))
}

/// Downloaded text chapter HTML for a folder (`chapter.html`), if complete.
pub fn local_text(path: &Path) -> Option<String> {
    if !path.is_dir() {
        return None;
    }
    let p = path.join(TEXT_FILE);
    let s = std::fs::read_to_string(&p).ok()?;
    if s.trim().is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Downloaded episode video file inside a chapter folder, if any.
pub fn local_video(path: &Path) -> Option<PathBuf> {
    if !path.is_dir() {
        return None;
    }
    listing(path)
        .into_iter()
        .find(|n| is_video_file(n))
        .map(|n| path.join(n))
}

/// Subtitle sidecar files (`episode.<lang>.ass/.srt/.vtt`) sitting next to a
/// downloaded episode video. Passed to mpv via `--sub-files-append` so
/// offline Sub episodes keep their subtitles (they previously played
/// subtitle-less even though the files were on disk).
pub fn local_subtitles(path: &Path) -> Vec<PathBuf> {
    if !path.is_dir() {
        return Vec::new();
    }
    let mut v: Vec<PathBuf> = listing(path)
        .into_iter()
        .filter(|n| {
            let l = n.to_lowercase();
            ["ass", "srt", "vtt", "ssa"].iter().any(|e| l.ends_with(&format!(".{e}")))
        })
        .map(|n| path.join(n))
        .collect();
    v.sort();
    v
}

fn subtitle_ext(url: &str) -> String {
    let path = url.split('?').next().unwrap_or(url).to_lowercase();
    for e in ["ass", "srt", "vtt", "ssa"] {
        if path.ends_with(&format!(".{e}")) {
            return e.to_string();
        }
    }
    "srt".to_string()
}

/// Fetches one subtitle track's bytes. Sends the episode video's HTTP
/// headers (Referer/User-Agent/…) — subtitle CDNs gate on them just like
/// the video does (the old header-less fetch 403'd and the download
/// silently ended up subtitle-less), and falls back to a synthesized
/// Referer of the subtitle's own origin when the video carries none.
/// Retries a few times on transient failures.
fn fetch_subtitle_bytes(url: &str, headers: &[(String, String)]) -> Result<Vec<u8>> {
    static C: std::sync::OnceLock<reqwest::blocking::Client> = std::sync::OnceLock::new();
    let client = C.get_or_init(|| reqwest::blocking::Client::builder().timeout(std::time::Duration::from_secs(10)).build().expect("http client"));
    let mut cmd = client.get(url);
    let mut sent_any = false;
    for (k, v) in headers {
        if !k.trim().is_empty() {
            cmd = cmd.header(k.as_str(), v.as_str());
            sent_any = true;
        }
    }
    if !sent_any {
        if let Ok(u) = reqwest::Url::parse(url) {
            if let Some(origin) = u.origin().ascii_serialization().into() {
                let origin: String = origin;
                if origin != "null" {
                    cmd = cmd.header("Referer", format!("{origin}/"));
                }
            }
        }
    }
    let mut last = anyhow!("no attempt");
    for attempt in 0..3 {
        let send: Result<Vec<u8>> = match cmd.try_clone() {
            Some(c) => c.send().and_then(|r| r.error_for_status()).and_then(|r| r.bytes()).map(|b| b.to_vec()).map_err(|e| anyhow!(e)),
            None => Err(anyhow!("subtitle request could not be cloned")),
        };
        match send {
            Ok(b) if !b.is_empty() => return Ok(b.to_vec()),
            Ok(_) => last = anyhow!("empty subtitle response"),
            Err(e) => last = anyhow!(e),
        }
        if attempt < 2 {
            std::thread::sleep(std::time::Duration::from_millis(400 * (attempt as u64 + 1)));
        }
    }
    Err(last)
}

/// Downloads every subtitle track of `video` as sidecars next to the
/// episode file in `dir` (`episode.<lang>.<ext>`), best-effort per track:
/// a track that still fails after retries is skipped (logged in the
/// returned count) so one dead CDN never fails the finished episode job.
fn download_subtitle_sidecars(video: &crate::source::VideoEntry, dir: &Path) -> (usize, usize) {
    let mut ok = 0usize;
    let mut failed = 0usize;
    for t in &video.subtitle_tracks {
        if t.url.trim().is_empty() {
            continue;
        }
        let lang = if t.lang.trim().is_empty() { "sub".to_string() } else { t.lang.trim().to_string() };
        let ext = subtitle_ext(&t.url);
        let dest_sub = dir.join(format!("episode.{lang}.{ext}"));
        match fetch_subtitle_bytes(&t.url, &video.headers) {
            Ok(bytes) if !bytes.is_empty() => {
                let _ = std::fs::write(&dest_sub, &bytes);
                ok += 1;
            }
            Ok(_) => failed += 1,
            Err(_) => failed += 1,
        }
    }
    (ok, failed)
}

/// Downloads one novel chapter: sanitised HTML → `<mdir>/<dirname>_tmp/chapter.html`, then rename.
pub fn download_text_chapter(html: &str, mdir: &Path, dirname: &str, prog: &Progress) -> Result<()> {
    prog.total.store(1, AO::SeqCst);
    prog.done.store(0, AO::SeqCst);
    prog.reset_bytes();
    prog.bytes_total.store(html.len() as u64, AO::SeqCst);
    if prog.cancel.load(AO::SeqCst) {
        return Err(anyhow!("cancelled"));
    }
    if let Some(root) = mdir.parent().and_then(|p| p.parent()) {
        ensure_root(root)?;
    }
    let tmp = mdir.join(format!("{dirname}{TMP_SUFFIX}"));
    std::fs::create_dir_all(&tmp)?;
    let part = tmp.join(format!("{TEXT_FILE}.part"));
    std::fs::write(&part, html)?;
    prog.bytes_done.store(html.len() as u64, AO::SeqCst);
    std::fs::rename(&part, tmp.join(TEXT_FILE))?;
    prog.done.store(1, AO::SeqCst);
    let dest = mdir.join(dirname);
    replace_dir(&tmp, &dest)?;
    Ok(())
}

/// Downloads one anime episode with ffmpeg into `<mdir>/<dirname>_tmp/episode.mkv`, then rename into place.
/// Parse a whole-number bitrate ("1498 kb/s", "8 Mb/s", "1200kbits/s")
/// out of ffmpeg stderr/banner text; bits-per-second, 0 = none found.
fn parse_bitrate_bps(text: &str) -> f64 {
    const UNITS: &[(&str, f64)] = &[
        ("gbps", 1_000_000_000.0),
        ("gb/s", 1_000_000_000.0),
        ("mbps", 1_000_000.0),
        ("mb/s", 1_000_000.0),
        ("kbps", 1_000.0),
        ("kb/s", 1_000.0),
        ("bps", 1.0),
        ("gbit/s", 1_000_000_000.0),
        ("mbit/s", 1_000_000.0),
        ("kbit/s", 1_000.0),
        ("bit/s", 1.0),
    ];
    let low = text.to_lowercase();
    for (unit, mult) in UNITS {
        let mut from = 0usize;
        while let Some(pos) = low[from..].find(unit) {
            let at = from + pos;
            // walk back over the number (" 1498.5 kb/s"), allowing a
            // space between the number and the unit
            let mut end = at;
            while end > 0 && low.as_bytes()[end - 1] == b' ' {
                end -= 1;
            }
            let mut start = end;
            while start > 0 && matches!(low.as_bytes()[start - 1], b'0'..=b'9' | b'.') {
                start -= 1;
            }
            if start < end {
                if let Ok(n) = low[start..end].trim().parse::<f64>() {
                    if n > 0.0 {
                        return n * mult;
                    }
                }
            }
            from = at + unit.len();
        }
    }
    0.0
}

/// Estimated total episode size in bytes from ffmpeg's input banner
/// (duration × overall bitrate). 0 = unknown. The estimate is only a
/// display total; the byte-growth fallback in `download_episode` refines
/// it once muxing is under way.
fn episode_total_estimate(duration_us: f64, banner: &str) -> u64 {
    if duration_us <= 0.0 {
        return 0;
    }
    let bps = parse_bitrate_bps(banner);
    if bps <= 0.0 {
        return 0;
    }
    ((duration_us / 1_000_000.0) * bps / 8.0) as u64
}

/// "00:24:27.08" → seconds, from an ffmpeg banner `Duration:` field. None
/// for the `Duration: N/A` form and anything unparseable.
fn parse_banner_duration_secs(banner: &str) -> Option<f64> {
    let rest = banner.split("Duration:").nth(1)?;
    // First token is the timestamp, followed by ", start: ..." in the banner.
    let time = rest.trim().split_whitespace().next()?.trim_end_matches(',');
    let mut parts = time.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    let secs = h * 3600.0 + m * 60.0 + s;
    (secs > 0.0).then_some(secs)
}

/// Runtime of a local episode file, read from the container header via the
/// ffmpeg input banner (`ffmpeg -i <file>` prints it and exits without
/// decoding). Used to backfill runtimes for downloaded episodes that never
/// got one stamped (synced from Android / downloaded by older builds) —
/// streamed episodes have no duration anywhere in the source API
/// (SEpisode/EpisodeType carry no duration field), so their runtime only
/// exists once mpv has opened them.
pub fn probe_duration(ffmpeg: &Path, file: &Path) -> Option<f64> {
    let out = std::process::Command::new(ffmpeg)
        .args(["-nostdin", "-i"])
        .arg(file)
        .output()
        .ok()?;
    let banner = String::from_utf8_lossy(&out.stderr);
    parse_banner_duration_secs(&banner)
}

/// Which codec strategy one ffmpeg attempt uses. `Copy` is the fast path
/// (lossless, no CPU); `AudioReencode` keeps video/subtitle copy but decodes
/// audio — the salvage path when stream copy dies on corrupt audio packets
/// (bad segments through extension proxies, e.g. AniWave's ad-image segments
/// make the HLS demuxer hand ffmpeg garbage AAC frames half the time).
/// `FullReencode` decodes everything — last resort when corrupt packets hit
/// the copied video stream too (decoder drops bad frames instead of the
/// muxer aborting on them).
#[derive(Clone, Copy, PartialEq)]
enum EpisodeCodecMode {
    Copy,
    AudioReencode,
    FullReencode,
}

impl EpisodeCodecMode {
    fn label(self) -> &'static str {
        match self {
            EpisodeCodecMode::Copy => "copy",
            EpisodeCodecMode::AudioReencode => "audio-reencode",
            EpisodeCodecMode::FullReencode => "full-reencode",
        }
    }
}

/// Append one line to the same player.log the player writes (best-effort).
/// Download attempts land here so a failure is diagnosable after the fact
/// instead of only surfacing the last attempt's error in the UI.
fn episode_log(msg: &str) {
    use std::io::Write as _;
    // Same resolver (incl. the "." fallback) as db/covers/player: one
    // definition of the data dir everywhere, instead of silently
    // dropping the log when dirs::data_dir() is None here only.
    let dir = crate::db::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("player.log")) {
        let _ = writeln!(f, "[tachipi-download] {msg}");
    }
}

/// One ffmpeg download attempt into `out`, reporting through `prog`.
/// Returns Ok on a clean exit; Err carries ffmpeg's stderr tail.
/// `seek_secs` > 0 input-seeks the source (resume: only the remainder is
/// fetched, into a second part file) and `base_bytes` is the size of the
/// partial file already held — both only affect the progress accounting
/// (percent/bytes continue from the partial instead of restarting at 0).
fn run_episode_ffmpeg(ffmpeg: &Path, video: &crate::source::VideoEntry, out: &Path, prog: &Progress, mode: EpisodeCodecMode, seek_secs: f64, base_bytes: u64) -> Result<Option<f64>> {
    // FFmpeg refuses an input ("Option not found") when given HLS options it
    // can't use, as with MP4 or DASH. The URL doesn't reliably say which it
    // is, so try with them and drop them only on that error.
    match run_episode_ffmpeg_once(ffmpeg, video, out, prog, mode, seek_secs, base_bytes, true) {
        Err(e) if e.to_string().contains("Option not found") => run_episode_ffmpeg_once(ffmpeg, video, out, prog, mode, seek_secs, base_bytes, false),
        r => r,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_episode_ffmpeg_once(ffmpeg: &Path, video: &crate::source::VideoEntry, out: &Path, prog: &Progress, mode: EpisodeCodecMode, seek_secs: f64, base_bytes: u64, hls_opts: bool) -> Result<Option<f64>> {
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.arg("-y");
    // External audio tracks (Aniyomi `audioTracks`): some hosters (AniWave
    // on certain episodes) serve a video-only stream with the audio as
    // separate track URLs. Playback appends them to mpv
    // (`--audio-files-append`), so downloads must mux them as extra inputs
    // or the episode file is silent while playback has audio.
    let audio_tracks: Vec<&crate::source::TrackEntry> = video.audio_tracks.iter().filter(|t| !t.url.trim().is_empty()).collect();
    let mut inputs: Vec<&str> = vec![video.url.as_str()];
    inputs.extend(audio_tracks.iter().map(|t| t.url.as_str()));
    for (idx, input_url) in inputs.iter().enumerate() {
        // Input options MUST precede `-i`: `-headers` (and stream-read args) placed
        // after `-i` are silently ignored by ffmpeg, so header-gated CDNs 403'd
        // every download while playback (mpv) worked. Headers go first, then the
        // filtered extension stream args, then the input. These options are
        // per-input, so they are repeated for every external audio input too.
        //
        // HLS segment-extension gate: many sources (bakayaro `/stream/<token>`,
        // MissAV's local proxy `/segment?url=…video0.jpeg&…`) serve playlists
        // whose segment URLs have no whitelisted extension. ffmpeg's HLS demuxer
        // rejects those with "is not in allowed_segment_extensions" → "Invalid
        // data found when processing input", while mpv plays them fine. Relaxing
        // the pickiness (read-only local download; URLs come from the already-
        // trusted extension resolution) makes ffmpeg accept what mpv accepts.
        if hls_opts {
            cmd.arg("-extension_picky").arg("0");
            cmd.arg("-allowed_segment_extensions")
                .arg("3gp,aac,avi,ac3,eac3,flac,mkv,m3u8,m4a,m4s,m4v,mpg,mov,mp2,mp3,mp4,mpeg,mpegts,ogg,ogv,oga,ts,vob,vtt,wav,webvtt,cmfv,cmfa,ec3,fmp4,html,jpeg,jpg,png,webp,mpd,m4p,264,265");
            cmd.arg("-allowed_extensions")
                .arg("3gp,aac,avi,ac3,eac3,flac,mkv,m3u8,m4a,m4s,m4v,mpg,mov,mp2,mp3,mp4,mpeg,mpegts,ogg,ogv,oga,ts,vob,vtt,wav,webvtt,cmfv,cmfa,ec3,fmp4,jpeg,jpg,png,webp,mpd,m4p,264,265,key");
            // Segment-level resilience: a 404/corrupt segment (ad slots in AniWave
            // playlists are image URLs, and CDN segments occasionally 404) retried
            // a few times covers transient blips; the demuxer then skips the hole
            // instead of aborting the whole episode with "Invalid data".
            cmd.arg("-seg_max_retry").arg("5");
        }
        // All headers in ONE `-headers` argument. ffmpeg's string options are
        // last-one-wins: passing `-headers` per header silently dropped every
        // header except the last (Anikage sends Referer + User-Agent; only the
        // UA reached bakayaro → 403 on every attempt while curl/mpv, which send
        // both, worked). Verified live against og.bakayaro.live.
        if !video.headers.is_empty() {
            let joined: String = video.headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
            cmd.arg("-headers").arg(joined);
        }
        // Bound any single read/write stall (proxy/CDN hang) so a wedged segment
        // fails the attempt instead of sitting forever — the queue would
        // otherwise never advance and the job looks "restarting"/frozen.
        cmd.arg("-rw_timeout").arg("60000000");
        if idx == 0 {
            // Extension-supplied ffmpeg args (Aniyomi `ffmpegStreamArgs`/`ffmpegVideoArgs`), filtered:
            // never let them override the input/output path or inject filters. These are
            // INPUT-side too — `-c:s srt` etc. belong before `-i` here; output-only flags
            // a source passed are still harmless no-ops before the input in ffmpeg.
            // Main input only: they describe the video stream, not the audio tracks.
            for (k, v) in crate::source::filter_ffmpeg_args(&video.ffmpeg_args) {
                cmd.arg(&k);
                if !v.is_empty() {
                    cmd.arg(&v);
                }
            }
        }
        // Re-encode attempts also need input-side error tolerance: `+genpts`
        // synthesizes timestamps across the demuxer's skipped-segment holes and
        // `ignore_err` keeps corrupt frames from aborting decode. Verified live
        // on MissAV 360p (full 2h10m file, exit 0) where plain audio-reencode
        // died at the AAC decoder.
        if mode != EpisodeCodecMode::Copy {
            cmd.arg("-fflags").arg("+genpts");
            cmd.arg("-err_detect").arg("ignore_err");
        }
        // Resume only: input-seek to the end of the partial already on disk.
        // Must stay an INPUT option (before `-i`) alongside the headers, and
        // applies to every input so resumed audio stays in sync with video.
        if seek_secs > 0.5 {
            cmd.arg("-ss").arg(format!("{seek_secs:.3}"));
        }
        cmd.arg("-i").arg(input_url);
    }
    if !audio_tracks.is_empty() {
        // Explicit maps: with extra inputs, ffmpeg's default stream
        // selection doesn't reliably take the external audio. `?` keeps
        // an input without that stream type from failing the attempt.
        cmd.arg("-map").arg("0:v:0");
        for (n, t) in audio_tracks.iter().enumerate() {
            cmd.arg("-map").arg(format!("{}:a:0?", n + 1));
            if !t.lang.trim().is_empty() {
                cmd.arg(format!("-metadata:s:a:{n}")).arg(format!("language={}", t.lang.trim()));
            }
        }
        cmd.arg("-map").arg("0:s?");
    }
    match mode {
        EpisodeCodecMode::Copy => {
            cmd.arg("-c").arg("copy");
        }
        EpisodeCodecMode::AudioReencode => {
            // `-copyts` off (default) + `make_zero` re-anchors timestamps after
            // the demuxer's skipped-segment holes; without it the muxer can die
            // with "Invalid argument" mid-file (seen on MissAV proxies).
            cmd.arg("-c:v").arg("copy").arg("-c:a").arg("aac").arg("-b:a").arg("160k").arg("-c:s").arg("copy").arg("-avoid_negative_ts").arg("make_zero");
        }
        EpisodeCodecMode::FullReencode => {
            cmd.arg("-c:v").arg("libx264").arg("-preset").arg("veryfast").arg("-crf").arg("18").arg("-c:a").arg("aac").arg("-b:a").arg("160k").arg("-c:s").arg("copy").arg("-avoid_negative_ts").arg("make_zero");
        }
    }
    cmd.arg("-progress").arg("pipe:2").arg(out);
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn()?;
    let mut stderr = child.stderr.take().unwrap();
    let reader = std::io::BufReader::new(&mut stderr);
    // Bytes written so far drive the MB display; ffmpeg reports
    // `total_size` (bytes muxed) in each progress block. The output file
    // size is the same number, sampled on each out_time tick.
    let last_bytes = std::cell::Cell::new(0u64);
    let mut last_pct = 0usize;
    // Total duration (µs) parsed from ffmpeg's input banner
    // ("Duration: 00:24:27.08, start: ...") — drives a REAL percent from
    // out_time_ms. Unknown (some HLS/DASH inputs) → keep the old slow
    // crawl so the bar still moves, capped below done.
    let mut duration_us: f64 = 0.0;
    // Display-total estimation for streamed inputs (the API gives no
    // Content-Length): seeded from the banner's duration × bitrate,
    // then refined by extrapolating bytes-so-far over media-time-so-far
    // (bytes_done × duration / out_time). Stored totals never shrink
    // below bytes already written, so "120 / 300 MB" stays monotonic.
    let mut banner = String::new();
    let mut est_total: u64 = 0;
    // Tail of ffmpeg's stderr (last error-ish lines) so a failed download
    // reports WHY (403, invalid data, …) instead of a generic message.
    let mut err_tail: Vec<String> = Vec::new();
    for line in reader.lines() {
        if prog.cancel.load(AO::SeqCst) {
            let _ = child.kill();
            return Err(anyhow!("cancelled"));
        }
        let Ok(line) = line else { break };
        {
            let t = line.trim();
            let low = t.to_lowercase();
            if !t.is_empty()
                && (low.contains("http error")
                    || low.contains("403")
                    || low.contains("401")
                    || low.contains("404")
                    || low.contains("invalid data")
                    || low.contains("could not")
                    || low.contains("failed")
                    || low.contains("error"))
            {
                err_tail.push(t.to_string());
                if err_tail.len() > 6 {
                    err_tail.remove(0);
                }
            }
        }
        if duration_us <= 0.0 && banner.len() < 64 * 1024 {
            if !line.is_empty() {
                banner.push_str(&line);
                banner.push('\n');
            }
        }
        if duration_us <= 0.0 {
            if let Some(d) = line.split("Duration:").nth(1) {
                let t = d.trim().split(',').next().unwrap_or("").trim();
                let parts: Vec<f64> = t.split(':').filter_map(|p| p.parse().ok()).collect();
                if parts.len() == 3 {
                    duration_us = ((parts[0] * 3600.0) + (parts[1] * 60.0) + parts[2]) * 1_000_000.0;
                    est_total = episode_total_estimate(duration_us, &banner);
                    if est_total > 0 {
                        prog.bytes_total.store(est_total.max(base_bytes + last_bytes.get()), AO::SeqCst);
                    }
                }
            }
        }
        if let Some(v) = line.strip_prefix("total_size=") {
            if let Ok(b) = v.trim().parse::<u64>() {
                if b > last_bytes.get() {
                    last_bytes.set(b);
                }
                prog.bytes_done.store(base_bytes + last_bytes.get(), AO::SeqCst);
            }
        }
        if let Some(v) = line.strip_prefix("out_time_ms=") {
            if let Ok(us) = v.trim().parse::<f64>() {
                // With an input seek (resume), out_time counts from the
                // seek point; the episode position is seek + out_time.
                let effective_us = us + seek_secs * 1_000_000.0;
                if duration_us > 0.0 {
                    let pct = ((effective_us / duration_us) * 100.0) as usize;
                    last_pct = pct.clamp(last_pct, 99);
                    // Refine the display total from actual muxed bytes:
                    // bytes_done so far covers `effective_us` of media
                    // time, so the whole episode is bytes × duration /
                    // effective_us. Keep it monotonic and never below
                    // what's already downloaded.
                    let done = base_bytes + last_bytes.get();
                    if done > 0 && effective_us > 0.0 {
                        let extrapolated = (done as f64 * duration_us / effective_us) as u64;
                        if extrapolated > est_total {
                            est_total = extrapolated;
                        }
                        prog.bytes_total.store(est_total.max(done), AO::SeqCst);
                    }
                } else {
                    last_pct = (last_pct + 1).min(97);
                }
                prog.done.store(last_pct, AO::SeqCst);
            }
        }
    }
    let status = child.wait()?;
    if !status.success() {
        let tail = if err_tail.is_empty() { String::new() } else { format!(": {}", err_tail.join(" | ")) };
        episode_log(&format!(
            "attempt mode={} exit={status} bytes={} url={} err={}",
            mode.label(),
            last_bytes.get(),
            video.url.chars().take(120).collect::<String>(),
            if err_tail.is_empty() { "(no stderr tail)".to_string() } else { err_tail.join(" | ") }
        ));
        return Err(anyhow!("ffmpeg failed to download the episode (exit {status}){tail}"));
    }
    episode_log(&format!("attempt mode={} OK bytes={} url={}", mode.label(), last_bytes.get(), video.url.chars().take(120).collect::<String>()));
    if prog.cancel.load(AO::SeqCst) {
        return Err(anyhow!("cancelled"));
    }
    prog.done.store(100, AO::SeqCst);
    prog.bytes_done.store(base_bytes + last_bytes.get(), AO::SeqCst);
    prog.bytes_total.store(base_bytes + last_bytes.get(), AO::SeqCst);
    // The banner duration, when ffmpeg reported one: the caller stamps
    // it as the episode's runtime so the series page can show it
    // without opening the episode first.
    Ok(if duration_us > 0.0 { Some(duration_us / 1_000_000.0) } else { None })
}

/// How much media time (seconds) a partial episode file already covers,
/// measured by demuxing it to null (packets only, no decode) and reading
/// ffmpeg's final progress timestamp. 0 = unknown/unreadable partial.
/// The container header of a killed mux carries no Duration, so the
/// banner probe (`probe_duration`) cannot answer this for partials.
fn probe_muxed_secs(ffmpeg: &Path, file: &Path) -> f64 {
    let null_out = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.arg("-nostdin").arg("-progress").arg("pipe:2").arg("-i").arg(file).args(["-c", "copy", "-f", "null", null_out]);
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let Ok(mut child) = cmd.spawn() else { return 0.0 };
    // Stream the progress dump line by line, keeping only the last
    // out_time_ms — buffering a whole demux's stderr could be tens of
    // MB for a large partial.
    let mut last_ms = 0.0f64;
    if let Some(stderr) = child.stderr.take() {
        let reader = std::io::BufReader::new(stderr);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if let Some(v) = line.strip_prefix("out_time_ms=") {
                if let Ok(ms) = v.trim().parse::<f64>() {
                    last_ms = ms;
                }
            }
        }
    }
    let _ = child.wait();
    last_ms / 1_000_000.0
}

/// Merges the partial (`episode.mkv`) and the resumed remainder
/// (`episode.part2.mkv`) in `tmp` with the concat demuxer (stream copy,
/// no re-encode). Both parts were produced by the same ffmpeg invocation
/// shape, so their streams line up; the caller verifies the merged
/// duration before trusting the result.
fn run_ffmpeg_concat(ffmpeg: &Path, list: &Path, out: &Path) -> Result<()> {
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.args(["-y", "-f", "concat", "-safe", "0", "-i"]).arg(list).args(["-c", "copy"]).arg(out);
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn()?;
    let status = child.wait()?;
    if !status.success() {
        return Err(anyhow!("concat failed (exit {status})"));
    }
    Ok(())
}

/// Resume attempt for a paused/cancelled episode download: input-seek
/// the source to the end of the partial already on disk, fetch only the
/// remainder (stream copy) into `episode.part2.mkv`, concat the parts
/// into `episode.mkv`, and verify the merged duration matches the full
/// episode duration. Returns Some(runtime) on verified success (the
/// partial has been replaced by the merged file); None on any failure,
/// with all scratch parts cleaned up so the caller can fall back to a
/// full download. The partial is NEVER promoted on its own — a truncated
/// file must not pose as a complete episode.
fn resume_episode(ffmpeg: &Path, video: &crate::source::VideoEntry, tmp: &Path, out: &Path, covered_secs: f64, base_bytes: u64, prog: &Progress) -> Option<Option<f64>> {
    let part2 = tmp.join("episode.part2.mkv");
    let merged = tmp.join("episode.merged.mkv");
    let list = tmp.join("concat.txt");
    let cleanup = |paths: &[&Path]| {
        for p in paths {
            let _ = std::fs::remove_file(p);
        }
    };
    cleanup(&[&part2, &merged, &list]);
    let run = run_episode_ffmpeg(ffmpeg, video, &part2, prog, EpisodeCodecMode::Copy, covered_secs, base_bytes);
    let dur = match run {
        Ok(d) => d,
        Err(_) => {
            cleanup(&[&part2, &list]);
            return None;
        }
    };
    if prog.cancel.load(AO::SeqCst) {
        cleanup(&[&part2, &list]);
        return None;
    }
    if std::fs::write(&list, "file 'episode.mkv'\nfile 'episode.part2.mkv'\n").is_err() {
        cleanup(&[&part2, &list]);
        return None;
    }
    if run_ffmpeg_concat(ffmpeg, &list, &merged).is_err() {
        cleanup(&[&part2, &merged, &list]);
        return None;
    }
    let merged_dur = probe_duration(ffmpeg, &merged);
    // Verify against the FULL episode duration (the part-2 run's banner
    // duration), not just the partial's span — otherwise a concat that
    // silently dropped part 2 would pass. Keyframe-seek overlap can
    // make the merged file slightly LONGER than the banner duration,
    // so only the lower bound is checked. Without a banner duration,
    // require the merged file to have actually grown past the partial.
    let merged_len = std::fs::metadata(&merged).map(|m| m.len()).unwrap_or(0);
    let verified = match (merged_dur, dur) {
        (Some(m), Some(full)) => m >= full * 0.95,
        (Some(m), None) => m > covered_secs && merged_len > base_bytes,
        _ => false,
    };
    cleanup(&[&part2, &list]);
    if !verified {
        cleanup(&[&merged]);
        return None;
    }
    let _ = std::fs::remove_file(out);
    match std::fs::rename(&merged, out) {
        Ok(()) => Some(dur.or(merged_dur)),
        Err(_) => {
            cleanup(&[&merged]);
            None
        }
    }
}

pub fn download_episode(ffmpeg: &Path, video: &crate::source::VideoEntry, mdir: &Path, dirname: &str, prog: &Progress) -> Result<Option<f64>> {
    prog.total.store(100, AO::SeqCst);
    prog.done.store(0, AO::SeqCst);
    prog.reset_bytes();
    if prog.cancel.load(AO::SeqCst) {
        return Err(anyhow!("cancelled"));
    }
    if let Some(root) = mdir.parent().and_then(|p| p.parent()) {
        ensure_root(root)?;
    }
    let tmp = mdir.join(format!("{dirname}{TMP_SUFFIX}"));
    std::fs::create_dir_all(&tmp)?;
    let out = tmp.join("episode.mkv");
    // Resume first when a usable partial is on disk: measure how much
    // media it covers, fetch only the remainder, and concat (see
    // resume_episode — every step verified, any failure falls back to
    // the full ladder below). A leftover partial is never promoted on
    // its own: the old shortcut renamed any non-empty episode.mkv into
    // place, so a truncated file (e.g. ffmpeg died halfway on a bad
    // audio packet) posed as a complete episode. (Subtitle sidecars
    // from a failed pass stay in the folder and are refreshed below on
    // success.)
    let mut ok = false;
    let mut found_duration: Option<f64> = None;
    // HLS: fetch all segments in parallel, then mux them from disk. Anything
    // else, or any failure, continues to the direct ffmpeg path below.
    let segments = tmp.join("segments");
    let counters = crate::hls::Counters { cancel: &prog.cancel, bytes_done: &prog.bytes_done, bytes_total: &prog.bytes_total, percent: &prog.done };
    // The parallel segment fetch only downloads the video playlist; with
    // external audio tracks it would produce a silent file (the audio
    // URLs are separate inputs for ffmpeg, below). Skip it in that case
    // and let the direct ffmpeg ladder mux everything.
    let has_ext_audio = video.audio_tracks.iter().any(|t| !t.url.trim().is_empty());
    if has_ext_audio {
        episode_log("external audio tracks present; skipping parallel segment fetch so ffmpeg muxes them");
    }
    let prefetch_result = if has_ext_audio {
        Ok::<Option<std::path::PathBuf>, anyhow::Error>(None)
    } else {
        crate::hls::prefetch(&video.url, &video.headers, &segments, &counters)
    };
    match prefetch_result {
        Ok(Some(playlist)) => {
            // HTTP headers and extension input args don't apply to local files.
            let local = crate::source::VideoEntry { url: playlist.to_string_lossy().into_owned(), ..Default::default() };
            for mode in [EpisodeCodecMode::Copy, EpisodeCodecMode::AudioReencode, EpisodeCodecMode::FullReencode] {
                if prog.cancel.load(AO::SeqCst) {
                    return Err(anyhow!("cancelled"));
                }
                if let Ok(dur) = run_episode_ffmpeg(ffmpeg, &local, &out, prog, mode, 0.0, 0) {
                    ok = true;
                    found_duration = dur;
                    break;
                }
            }
        }
        Ok(None) => {}
        Err(e) => episode_log(&format!("parallel download failed, using ffmpeg: {e}")),
    }
    if prog.cancel.load(AO::SeqCst) {
        return Err(anyhow!("cancelled"));
    }
    if !ok {
        prog.done.store(0, AO::SeqCst);
        prog.reset_bytes();
    }
    if let Ok(md) = std::fs::metadata(&out) {
        if !ok && md.len() > 0 && !prog.cancel.load(AO::SeqCst) {
            let covered = probe_muxed_secs(ffmpeg, &out);
            if covered > 5.0 && !prog.cancel.load(AO::SeqCst) {
                if let Some(dur) = resume_episode(ffmpeg, video, &tmp, &out, covered, md.len(), prog) {
                    ok = true;
                    found_duration = dur;
                }
            }
        }
    }
    // Attempt ladder: stream copy (fast, lossless) → audio re-encode
    // (survives corrupt AAC packets from bad proxy segments) → full
    // re-encode (survives corrupt video packets too). Each attempt's error
    // is kept and reported — discarding a retry's error (the old behaviour)
    // hid exactly the evidence needed to tell "bad segment" from "dead URL".
    let mut errors: Vec<String> = Vec::new();
    if !ok {
        let _ = std::fs::remove_file(&out);
        for mode in [EpisodeCodecMode::Copy, EpisodeCodecMode::AudioReencode, EpisodeCodecMode::FullReencode] {
            if prog.cancel.load(AO::SeqCst) {
                return Err(anyhow!("cancelled"));
            }
            prog.done.store(0, AO::SeqCst);
            prog.reset_bytes();
            let _ = std::fs::remove_file(&out);
            match run_episode_ffmpeg(ffmpeg, video, &out, prog, mode, 0.0, 0) {
                Ok(dur) => {
                    ok = true;
                    found_duration = dur;
                    break;
                }
                Err(e) => errors.push(format!("[{}] {e}", mode.label())),
            }
        }
    }
    if !ok {
        return Err(anyhow!("episode download failed on all attempts: {}", errors.join(" ;; ")));
    }
    // Subtitle sidecars next to the video (Aniyomi downloads keep subs beside
    // the episode file so offline mpv picks them up by name/lang). Sent with
    // the video's headers + retries — header-less fetches 403 on gated CDNs
    // and previously left every download subtitle-less.
    let _ = download_subtitle_sidecars(video, &tmp);
    let _ = std::fs::remove_dir_all(&segments);
    let dest = mdir.join(dirname);
    replace_dir(&tmp, &dest)?;
    Ok(found_duration)
}

/// One downloaded series found on disk: source folder name, series folder name, chapter count.
#[derive(Debug, Clone, PartialEq)]
pub struct OnDiskSeries {
    pub source_dir: String,
    pub title_dir: String,
    pub chapters: usize,
}

/// One directory pass instead of three (`has_images` + `has_text` +
/// `has_video` each listed the chapter folder — `scan_downloaded_series`
/// runs this for every chapter of every series on disk).
fn has_downloaded_content(path: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(path) else { return false };
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if is_image(name) && !name.ends_with(".part") {
            return true;
        }
        if is_video_file(name) {
            return true;
        }
        if name == TEXT_FILE && e.metadata().map(|m| m.len() > 0).unwrap_or(false) {
            return true;
        }
    }
    false
}

/// A completed chapter on disk: an image folder with at least one page, a .cbz
/// file, a novel folder with `chapter.html`, or an episode folder with a video
/// file. Interrupted downloads live in `<name>_tmp` folders and never count.
fn is_downloaded_chapter(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if name.starts_with('.') || name.ends_with(TMP_SUFFIX) {
        return false;
    }
    if path.is_dir() {
        has_downloaded_content(path)
    } else {
        name.to_lowercase().ends_with(".cbz")
    }
}

/// Walks `<root>/<Source (LANG)>/<Series>/<Chapter…>` and reports every series that has at
/// least one downloaded chapter. Used to auto-add downloaded series to the library.
pub fn scan_downloaded_series(root: &Path) -> Vec<OnDiskSeries> {
    let mut out = vec![];
    let Ok(sources) = std::fs::read_dir(root) else { return out };
    for s in sources.flatten() {
        if !s.path().is_dir() {
            continue;
        }
        let source_dir = s.file_name().to_string_lossy().to_string();
        let Ok(titles) = std::fs::read_dir(s.path()) else { continue };
        for t in titles.flatten() {
            if !t.path().is_dir() {
                continue;
            }
            let Ok(chs) = std::fs::read_dir(t.path()) else { continue };
            let chapters = chs.flatten().filter(|c| is_downloaded_chapter(&c.path())).count();
            if chapters > 0 {
                out.push(OnDiskSeries { source_dir: source_dir.clone(), title_dir: t.file_name().to_string_lossy().to_string(), chapters });
            }
        }
    }
    out
}

pub fn delete_chapter(mdir: &Path, scanlator: &str, name: &str) -> Result<()> {
    if let Some(p) = find_chapter(mdir, scanlator, name) {
        if p.is_dir() {
            std::fs::remove_dir_all(p)?;
        } else {
            std::fs::remove_file(p)?;
        }
    }
    Ok(())
}

fn is_image(name: &str) -> bool {
    // Extension check without lowercasing/allocating the whole name (this
    // runs per entry in folder listings and zip central directories).
    match name.rsplit_once('.') {
        Some((_, ext)) => ["jpg", "jpeg", "png", "webp", "gif", "bmp", "avif"].iter().any(|e| ext.eq_ignore_ascii_case(e)),
        None => false,
    }
}

/// Number of page images in a downloaded chapter (folder or .cbz) WITHOUT
/// building/sorting the page list — `local_pages` allocates a
/// `file:`/`cbz:` string per page and natural-sorts only to be read for its
/// length by the series page.
pub fn page_count(path: &Path) -> usize {
    if path.is_dir() {
        let Ok(rd) = std::fs::read_dir(path) else { return 0 };
        let mut n = 0;
        for e in rd.flatten() {
            let name = e.file_name();
            if let Some(name) = name.to_str() {
                if is_image(name) && !name.ends_with(".part") {
                    n += 1;
                }
            }
        }
        n
    } else {
        let Ok(f) = std::fs::File::open(path) else { return 0 };
        let Ok(ar) = zip::ZipArchive::new(f) else { return 0 };
        ar.file_names().filter(|n| is_image(n)).count()
    }
}

fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let (mut n1, mut n2) = (String::new(), String::new());
                while let Some(c) = x.peek().copied().filter(|c| c.is_ascii_digit()) { n1.push(c); x.next(); }
                while let Some(c) = y.peek().copied().filter(|c| c.is_ascii_digit()) { n2.push(c); y.next(); }
                let (t1, t2) = (n1.trim_start_matches('0'), n2.trim_start_matches('0'));
                let o = t1.len().cmp(&t2.len()).then(t1.cmp(t2));
                if o != Ordering::Equal { return o; }
            }
            (Some(c), Some(d)) => {
                let o = c.to_lowercase().cmp(d.to_lowercase());
                if o != Ordering::Equal { return o; }
                x.next();
                y.next();
            }
        }
    }
}

/// Page "URLs" for a downloaded chapter: `file:<path>` or `cbz:<zip>\u{1}<entry>`.
pub fn local_pages(path: &Path) -> Result<Vec<String>> {
    let mut v: Vec<String> = if path.is_dir() {
        listing(path).into_iter().filter(|n| is_image(n) && !n.ends_with(".part")).collect()
    } else {
        let ar = zip::ZipArchive::new(std::fs::File::open(path)?)?;
        ar.file_names().filter(|n| is_image(n)).map(String::from).collect()
    };
    v.sort_by(|a, b| natural_cmp(a, b));
    Ok(v
        .into_iter()
        .map(|n| if path.is_dir() { format!("file:{}", path.join(&n).display()) } else { format!("cbz:{}{SEP}{n}", path.display()) })
        .collect())
}

pub fn read_local(url: &str) -> Result<Vec<u8>> {
    if let Some(p) = url.strip_prefix("file:") {
        return Ok(std::fs::read(p)?);
    }
    let rest = url.strip_prefix("cbz:").ok_or_else(|| anyhow!("not a local page"))?;
    let (zip_path, entry) = rest.split_once(SEP).ok_or_else(|| anyhow!("bad cbz page"))?;
    // Cache decompressed pages keyed by (zip path, entry), validated by the
    // zip's (len, mtime): paging through a .cbz chapter re-opened and
    // re-parsed the whole archive (and re-decompressed) for every page.
    use std::sync::{Arc, Mutex, OnceLock};
    static CBZ_CACHE: OnceLock<Mutex<std::collections::HashMap<(String, String), ((u64, Option<std::time::SystemTime>), Arc<Vec<u8>>)>>> = OnceLock::new();
    let cache = CBZ_CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let stamp = std::fs::metadata(zip_path).map(|md| (md.len(), md.modified().ok())).unwrap_or((0, None));
    let key = (zip_path.to_string(), entry.to_string());
    if let Some((s, bytes)) = cache.lock().unwrap().get(&key) {
        if *s == stamp {
            return Ok((**bytes).clone());
        }
    }
    let buf = {
        let mut ar = zip::ZipArchive::new(std::fs::File::open(zip_path)?)?;
        let mut f = ar.by_name(entry)?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        buf
    };
    {
        let mut cache = cache.lock().unwrap();
        if cache.len() > 256 {
            cache.clear();
        }
        cache.insert(key, (stamp, Arc::new(buf.clone())));
    }
    Ok(buf)
}

fn image_ext(bytes: &[u8]) -> &'static str {
    match image::guess_format(bytes) {
        Ok(image::ImageFormat::Png) => "png",
        Ok(image::ImageFormat::WebP) => "webp",
        Ok(image::ImageFormat::Gif) => "gif",
        _ => "jpg",
    }
}

/// Page images fetched in parallel per chapter.
const PAGE_WORKERS: usize = 6;

/// Fetches one page image. When `prog` is given, the response's
/// Content-Length is added to the job's byte total up front (so the MB
/// display can show "done / total") and bytes are counted as they stream
/// in (so a single large page still moves the MB counter).
fn fetch(url: &str, prog: Option<&Progress>) -> Result<Vec<u8>> {
    let mut last = anyhow!("no attempt");
    for try_idx in 0..3 {
        // A cancelled/paused job must stop promptly, not burn its whole
        // retry ladder (3 attempts + sleeps) while the queue slot — and
        // the user's next click — waits on it.
        if let Some(p) = prog {
            if p.cancel.load(AO::SeqCst) {
                return Err(anyhow!("cancelled"));
            }
        }
        // Raised when the server says it is being hit too fast.
        let mut wait_ms = 600u64;
        let attempt: Result<Vec<u8>> = (|| {
            let mut req = client().get(url);
            if let Some(cookie) = crate::webview::cookies_for_url(url) {
                req = req.header("Cookie", cookie);
            }
            let resp = req.send()?;
            if matches!(resp.status().as_u16(), 429 | 503) {
                let secs = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok()).unwrap_or(3);
                wait_ms = secs.clamp(1, 15) * 1000;
            }
            let mut resp = resp.error_for_status()?;
            if let (Some(p), Some(len)) = (prog, resp.content_length()) {
                p.bytes_total.fetch_add(len, AO::SeqCst);
            }
            let mut buf = Vec::with_capacity(resp.content_length().unwrap_or(0).min(16 * 1024 * 1024) as usize);
            let mut chunk = [0u8; 64 * 1024];
            loop {
                let n = resp.read(&mut chunk)?;
                if n == 0 {
                    break;
                }
                if let Some(p) = prog {
                    p.bytes_done.fetch_add(n as u64, AO::SeqCst);
                    if p.cancel.load(AO::SeqCst) {
                        return Err(anyhow!("cancelled"));
                    }
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Ok(buf)
        })();
        match attempt {
            Ok(b) if !b.is_empty() => return Ok(b),
            Ok(_) => last = anyhow!("empty image"),
            Err(e) => {
                if let Some(p) = prog {
                    if p.cancel.load(AO::SeqCst) {
                        return Err(anyhow!("cancelled"));
                    }
                }
                last = e;
            }
        }
        if try_idx < 2 {
            std::thread::sleep(std::time::Duration::from_millis(wait_ms));
        }
    }
    Err(last)
}

/// Snapshot of already-downloaded pages in a resume folder:
/// page number -> byte length, from ONE directory read (the workers used
/// to re-list the folder per page, twice per resumed page).
fn resumed_pages(dir: &Path) -> std::collections::HashMap<usize, u64> {
    let mut map = std::collections::HashMap::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.ends_with(".part") {
                continue;
            }
            if let Some((num, _)) = name.split_once('.') {
                if let Ok(n) = num.parse::<usize>() {
                    if name.starts_with(&format!("{n:03}.")) {
                        if let Ok(m) = e.metadata() {
                            map.insert(n, m.len());
                        }
                    }
                }
            }
        }
    }
    map
}

/// Downloads one chapter into `<mdir>/<dirname>_tmp`, then renames it (or zips it to .cbz).
/// A failed/paused job keeps its _tmp folder so a retry resumes where it stopped.
pub fn download_chapter(src: &dyn Source, mkey: &str, ckey: &str, mdir: &Path, dirname: &str, cbz: bool, prog: &Progress) -> Result<()> {
    let pages = src.pages(mkey, ckey)?;
    if pages.is_empty() {
        return Err(anyhow!("chapter has no pages"));
    }
    prog.total.store(pages.len(), AO::SeqCst);
    prog.done.store(0, AO::SeqCst);
    prog.reset_bytes();
    if let Some(root) = mdir.parent().and_then(|p| p.parent()) {
        ensure_root(root)?;
    }
    let tmp = mdir.join(format!("{dirname}{TMP_SUFFIX}"));
    std::fs::create_dir_all(&tmp)?;
    let resumed = resumed_pages(&tmp);
    // Seed the counters from the pages already in the _tmp folder BEFORE
    // the workers start, so a resumed job opens at its true progress
    // instead of flashing 0/total while the workers re-add the resumed
    // pages one by one (which read as "resume restarted the download").
    {
        let (mut seed_done, mut seed_bytes) = (0usize, 0u64);
        for (n, len) in &resumed {
            if *n >= 1 && *n <= pages.len() {
                seed_done += 1;
                seed_bytes += *len;
            }
        }
        prog.done.store(seed_done, AO::SeqCst);
        prog.bytes_done.store(seed_bytes, AO::SeqCst);
        prog.bytes_total.store(seed_bytes, AO::SeqCst);
    }

    let next = AtomicUsize::new(0);
    let err: Mutex<Option<String>> = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..PAGE_WORKERS {
            s.spawn(|| loop {
                if prog.cancel.load(AO::SeqCst) || err.lock().unwrap().is_some() {
                    break;
                }
                let i = next.fetch_add(1, AO::SeqCst);
                if i >= pages.len() {
                    break;
                }
                if resumed.contains_key(&(i + 1)) {
                    // Already counted in the upfront seed above.
                    continue;
                }
                let res = fetch(&pages[i], Some(prog)).and_then(|b| {
                    // Re-check right before writing: a job cancelled (and
                    // possibly re-queued) while this page was in flight
                    // must not leave a stale page behind for the new run.
                    if prog.cancel.load(AO::SeqCst) {
                        return Err(anyhow!("cancelled"));
                    }
                    let name = format!("{:03}.{}", i + 1, image_ext(&b));
                    let part = tmp.join(format!("{name}.part"));
                    std::fs::write(&part, &b)?;
                    std::fs::rename(&part, tmp.join(name))?;
                    Ok(())
                });
                match res {
                    Ok(()) => { prog.done.fetch_add(1, AO::SeqCst); }
                    Err(e) => { *err.lock().unwrap() = Some(format!("page {}: {e}", i + 1)); }
                }
            });
        }
    });
    if prog.cancel.load(AO::SeqCst) {
        return Err(anyhow!("cancelled"));
    }
    if let Some(e) = err.into_inner().unwrap() {
        return Err(anyhow!(e));
    }

    if cbz {
        let zip_tmp = mdir.join(format!("{dirname}.cbz{TMP_SUFFIX}"));
        {
            let mut zw = zip::ZipWriter::new(std::fs::File::create(&zip_tmp)?);
            let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            let mut names = listing(&tmp);
            names.sort_by(|a, b| natural_cmp(a, b));
            for n in names.iter().filter(|n| is_image(n)) {
                zw.start_file(n.as_str(), opts)?;
                zw.write_all(&std::fs::read(tmp.join(n))?)?;
            }
            zw.finish()?;
        }
        replace_file(&zip_tmp, &mdir.join(format!("{dirname}.cbz")))?;
        std::fs::remove_dir_all(&tmp)?;
    } else {
        let dest = mdir.join(dirname);
        replace_dir(&tmp, &dest)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{ChapterEntry, Listing, MangaEntry};
    use std::net::TcpListener;

    #[test]
    fn filenames_match_android() {
        assert_eq!(valid_filename("What?: A/B*"), "What__ A_B_");
        assert_eq!(valid_filename("..  "), "(invalid)");
        assert_eq!(chapter_dir_name("Group", "Ch.1: Start", false), "Group_Ch.1_ Start");
        assert_eq!(chapter_dir_name("", "Ch.1", false), "Ch.1");
        assert_eq!(chapter_dir_name("", "Ch.1", true), "_Ch.1");
        // Windows reserved device names get an underscore prefix (they
        // cannot be created on Windows; identical result everywhere).
        assert_eq!(valid_filename("CON"), "_CON");
        assert_eq!(valid_filename("con.txt"), "_con.txt");
        assert_eq!(valid_filename("COM1"), "_COM1");
        assert_eq!(valid_filename("Console"), "Console");
        // Byte cap: 100 CJK chars = 100 UTF-16 units but 300 bytes —
        // truncated to fit 240 bytes (80 chars), not 240 units.
        let long = "\u{6f22}".repeat(100);
        let v = valid_filename(&long);
        assert!(v.len() <= 240 && v.len() >= 237, "byte-capped length {}", v.len());
        assert_eq!(v.chars().count(), 80);
    }

    #[test]
    fn hidden_root_is_sibling_of_downloads() {
        // Platform-native literals only: a backslash path has no parent
        // separator on Unix (this test runs on the Linux/macOS CI legs).
        #[cfg(windows)]
        assert_eq!(
            hidden_root_for(Path::new(r"C:\Users\me\Documents\TachiPi\downloads")),
            PathBuf::from(r"C:\Users\me\Documents\TachiPi\hidden")
        );
        #[cfg(unix)]
        assert_eq!(hidden_root_for(Path::new("/home/me/TachiPi/downloads")), PathBuf::from("/home/me/TachiPi/.hidden"));
        // Component-joined paths behave the same on every platform.
        let root = PathBuf::from("base").join("TachiPi").join("downloads");
        assert_eq!(hidden_root_for(&root), PathBuf::from("base").join("TachiPi").join(HIDDEN_DIR_NAME));
        assert_eq!(hidden_root_for(Path::new("downloads")), PathBuf::from(HIDDEN_DIR_NAME));
    }

    #[cfg(windows)]
    #[test]
    fn hide_dir_sets_hidden_attribute() {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{GetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
        let dir = std::env::temp_dir().join(format!("tachipi-hide-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        ensure_hidden_root(&dir).unwrap();
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        let flags = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
        assert_ne!(flags, u32::MAX, "GetFileAttributesW failed");
        assert_ne!(flags & FILE_ATTRIBUTE_HIDDEN.0, 0, "hidden attribute not set");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_dir_merge_moves_and_merges() {
        let base = std::env::temp_dir().join(format!("tachipi-move-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let from = base.join("downloads").join("Src (EN)").join("Series");
        let dest = base.join("hidden").join("Src (EN)").join("Series");
        std::fs::create_dir_all(from.join("Ch. 1")).unwrap();
        std::fs::write(from.join("Ch. 1").join("001.jpg"), b"one").unwrap();
        std::fs::create_dir_all(from.join("Ch. 2")).unwrap();
        std::fs::write(from.join("Ch. 2").join("001.jpg"), b"two").unwrap();
        // dest already has Ch. 2 (older copy) — the moved one must win.
        std::fs::create_dir_all(dest.join("Ch. 2")).unwrap();
        std::fs::write(dest.join("Ch. 2").join("001.jpg"), b"stale").unwrap();
        move_dir_merge(&from, &dest).unwrap();
        assert!(!from.exists());
        assert_eq!(std::fs::read(dest.join("Ch. 1").join("001.jpg")).unwrap(), b"one");
        assert_eq!(std::fs::read(dest.join("Ch. 2").join("001.jpg")).unwrap(), b"two");
        // plain rename path (no dest yet)
        let from2 = base.join("downloads").join("Src (EN)").join("Other");
        let dest2 = base.join("hidden").join("Src (EN)").join("Other");
        std::fs::create_dir_all(&from2).unwrap();
        std::fs::write(from2.join("x.txt"), b"x").unwrap();
        move_dir_merge(&from2, &dest2).unwrap();
        assert!(dest2.join("x.txt").exists() && !from2.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn natural_sort() {
        let mut v = vec!["10.jpg", "2.jpg", "001.jpg"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["001.jpg", "2.jpg", "10.jpg"]);
    }

    #[test]
    fn ffmpeg_banner_bitrate_and_total_estimate() {
        // Typical ffmpeg input banner (overall bitrate on the Duration line).
        let banner = "Input #0, matroska,webm, from 'https://cdn.example/ep.mkv':\n  Duration: 00:24:27.08, start: 0.000000, bitrate: 1498 kb/s\n    Stream #0:0: Video: h264, 1920x1080, 1300 kb/s, 23.98 fps\n    Stream #0:1: Audio: aac, 48000 Hz, 128 kb/s\n";
        let dur_us = (24.0 * 60.0 + 27.08) * 1_000_000.0; // 00:24:27.08 = 1467.08 s
        let total = episode_total_estimate(dur_us, banner);
        // 1467.08s × 1498 kb/s ÷ 8 ≈ 274.7 MB
        assert!((274_000_000..276_000_000).contains(&total), "total={total}");
        assert_eq!(parse_bitrate_bps("8 Mb/s"), 8_000_000.0);
        assert_eq!(parse_bitrate_bps("no bitrate here"), 0.0);
        assert!((parse_banner_duration_secs(banner).unwrap() - 1467.08).abs() < 1e-9);
        assert_eq!(parse_banner_duration_secs("Duration: N/A, start: 0.0"), None);
        assert_eq!(parse_banner_duration_secs("no banner here"), None);
        assert_eq!(episode_total_estimate(0.0, banner), 0);
        assert_eq!(episode_total_estimate(dur_us, "Duration: 00:24:27.08"), 0);
    }

    struct Fake(String);
    impl Source for Fake {
        fn popular(&self, _: u32) -> Result<Listing> { unimplemented!() }
        fn latest(&self, _: u32) -> Result<Listing> { unimplemented!() }
        fn search(&self, _: &str, _: u32) -> Result<Listing> { unimplemented!() }
        fn details(&self, _: &str) -> Result<MangaEntry> { unimplemented!() }
        fn chapters(&self, _: &str) -> Result<Vec<ChapterEntry>> { unimplemented!() }
        fn pages(&self, _: &str, _: &str) -> Result<Vec<String>> {
            Ok((0..3).map(|i| format!("{}/p{i}.png", self.0)).collect())
        }
    }

    fn serve_png() -> String {
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(4, 4).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let (mut s, png) = (s, png.clone());
                std::thread::spawn(move || {
                    let mut b = [0u8; 2048];
                    let _ = s.read(&mut b);
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", png.len());
                    let _ = s.write_all(&png);
                });
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn download_dir_and_cbz() {
        let base = serve_png();
        let root = std::env::temp_dir().join(format!("tachipi-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mdir = manga_dir(&root, "MangaDex (EN)", "My: Manga");
        let name = chapter_dir_name("Grp", "Ch.1", false);
        download_chapter(&Fake(base.clone()), "m", "c", &mdir, &name, false, &Progress::default()).unwrap();
        assert!(root.join(".nomedia").exists());
        assert!(root.join("MangaDex (EN)/My_ Manga/Grp_Ch.1/001.png").exists());
        assert!(root.join("MangaDex (EN)/My_ Manga/Grp_Ch.1/003.png").exists());
        assert!(!mdir.join("Grp_Ch.1_tmp").exists());
        let set = downloaded_set(&mdir, &[(1, "Grp".into(), "Ch.1".into()), (2, "".into(), "Ch.2".into())]);
        assert_eq!(set, HashSet::from([1]));
        let pages = local_pages(&find_chapter(&mdir, "Grp", "Ch.1").unwrap()).unwrap();
        assert_eq!(pages.len(), 3);
        assert!(!read_local(&pages[0]).unwrap().is_empty());

        download_chapter(&Fake(base), "m", "c", &mdir, "Ch.2", true, &Progress::default()).unwrap();
        let cbz = mdir.join("Ch.2.cbz");
        assert!(cbz.exists() && !mdir.join("Ch.2_tmp").exists());
        let pages = local_pages(&find_chapter(&mdir, "", "Ch.2").unwrap()).unwrap();
        assert_eq!(pages.len(), 3);
        assert!(!read_local(&pages[2]).unwrap().is_empty());
        delete_chapter(&mdir, "", "Ch.2").unwrap();
        assert!(!cbz.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn page_count_and_downloaded_map_match_old_paths() {
        // The series-page fast path: one listing resolves every chapter,
        // and page_count counts without building/sorting the page list.
        let root = std::env::temp_dir().join(format!("tachipi-pagecount-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mdir = root.join("Series");
        std::fs::create_dir_all(&mdir).unwrap();
        let d = mdir.join(chapter_dir_name("Grp", "Ch.1", false));
        std::fs::create_dir_all(&d).unwrap();
        for p in 1..=3 {
            std::fs::write(d.join(format!("{p:03}.JPG")), b"x").unwrap();
        }
        std::fs::write(d.join("notes.txt"), b"x").unwrap();
        std::fs::write(d.join("004.jpg.part"), b"x").unwrap();
        // A .cbz chapter next to the folder one.
        {
            use std::io::Write as _;
            let f = std::fs::File::create(mdir.join("Ch.2.cbz")).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            for n in ["001.jpg", "002.png", "readme.txt"] {
                zw.start_file(n, zip::write::SimpleFileOptions::default()).unwrap();
                zw.write_all(b"x").unwrap();
            }
            zw.finish().unwrap();
        }
        let chapters = vec![(1i64, "Grp".to_string(), "Ch.1".to_string()), (2, "".to_string(), "Ch.2".to_string()), (3, "".to_string(), "Ch.3".to_string())];
        let map = downloaded_map(&mdir, &chapters);
        assert_eq!(map.len(), 2, "folder + cbz chapters resolve, missing one does not: {map:?}");
        assert_eq!(page_count(&map[&1]), 3);
        assert_eq!(page_count(&map[&1]), local_pages(&map[&1]).unwrap().len());
        assert_eq!(page_count(&map[&2]), 2);
        assert_eq!(page_count(&map[&2]), local_pages(&map[&2]).unwrap().len());
        // Empty/novel-like folder yields 0.
        let empty = mdir.join("Empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(page_count(&empty), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn subtitle_sidecars_carry_video_headers() {
        use std::io::{Read, Write};
        // Gated subtitle CDN stand-in: 403 unless the request carries the
        // episode video's Referer + User-Agent (the old header-less fetch
        // got exactly this 403 and silently produced no sidecars).
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let mut s = s;
                let mut req = Vec::new();
                let mut buf = [0u8; 2048];
                loop {
                    match s.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            req.extend_from_slice(&buf[..n]);
                            if req.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let text = String::from_utf8_lossy(&req).to_lowercase();
                let gated_ok = text.contains("referer: https://embed.example") && text.contains("user-agent: testagent");
                let (head, body): (&str, &[u8]) = if gated_ok {
                    ("HTTP/1.1 200 OK\r\nContent-Type: text/vtt\r\nConnection: close\r\n\r\n", b"WEBVTT\n\n00:00.000 --> 00:01.000\nHello\n")
                } else {
                    ("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", b"")
                };
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(body);
            }
        });
        let dir = std::env::temp_dir().join(format!("tachipi-subs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let video = crate::source::VideoEntry {
            subtitle_tracks: vec![crate::source::TrackEntry { url: format!("http://{addr}/subs/eng.vtt"), lang: "en".into(), title: String::new() }],
            headers: vec![
                ("Referer".into(), "https://embed.example/watch".into()),
                ("User-Agent".into(), "TestAgent/1.0".into()),
            ],
            ..Default::default()
        };
        let (ok, failed) = download_subtitle_sidecars(&video, &dir);
        assert_eq!((ok, failed), (1, 0));
        let sidecar = dir.join("episode.en.vtt");
        assert!(sidecar.exists(), "subtitle sidecar must land next to the episode");
        assert!(std::fs::read_to_string(&sidecar).unwrap().contains("Hello"));
        // …and offline playback discovery picks it up from the same folder.
        assert_eq!(local_subtitles(&dir), vec![sidecar]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_finds_downloaded_series_and_ignores_junk() {
        let root = std::env::temp_dir().join(format!("tachipi-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let done = root.join("MangaDex (EN)/Some Manga/Ch. 1");
        std::fs::create_dir_all(&done).unwrap();
        std::fs::write(done.join("001.jpg"), b"x").unwrap();
        // finished .cbz chapter for another series
        let other = root.join("MangaDex (EN)/Other Manga");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("Ch. 9.cbz"), b"x").unwrap();
        // interrupted download and empty/plain folders must not count
        std::fs::create_dir_all(root.join("MangaDex (EN)/Partial Manga/Ch. 1_tmp")).unwrap();
        std::fs::write(root.join("MangaDex (EN)/Partial Manga/Ch. 1_tmp/001.part"), b"x").unwrap();
        std::fs::create_dir_all(root.join("MangaDex (EN)/Empty Manga")).unwrap();
        std::fs::create_dir_all(root.join("MangaDex (EN)/NotAChapter")).unwrap();
        std::fs::write(root.join("MangaDex (EN)/NotAChapter/readme.txt"), b"x").unwrap();
        std::fs::write(root.join(".nomedia"), b"").unwrap();

        let mut found = scan_downloaded_series(&root);
        found.sort_by(|a, b| a.title_dir.cmp(&b.title_dir));
        assert_eq!(
            found,
            vec![
                OnDiskSeries { source_dir: "MangaDex (EN)".into(), title_dir: "Other Manga".into(), chapters: 1 },
                OnDiskSeries { source_dir: "MangaDex (EN)".into(), title_dir: "Some Manga".into(), chapters: 1 },
            ]
        );
        assert!(scan_downloaded_series(&root.join("does-not-exist")).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
