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
    let mut units = 0;
    for c in name.chars() {
        units += c.len_utf16();
        if units > 240 {
            break;
        }
        let bad = (c as u32) < 0x20 || matches!(c, '"' | '*' | '/' | ':' | '<' | '>' | '?' | '\\' | '|' | '\u{7f}');
        out.push(if bad { '_' } else { c });
    }
    out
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
    root.join(source_dir).join(valid_filename(title))
}

pub fn ensure_root(root: &Path) -> Result<()> {
    std::fs::create_dir_all(root)?;
    let nm = root.join(".nomedia");
    if !nm.exists() {
        std::fs::File::create(nm)?;
    }
    Ok(())
}

fn listing(mdir: &Path) -> Vec<String> {
    std::fs::read_dir(mdir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default()
}

/// Existing chapter dir or .cbz (case-insensitive, like Tachiyomi's findFile(.., true)).
pub fn find_chapter(mdir: &Path, scanlator: &str, name: &str) -> Option<PathBuf> {
    let files = listing(mdir);
    for n in valid_chapter_names(scanlator, name) {
        for cand in [n.clone(), format!("{n}.cbz")] {
            if let Some(f) = files.iter().find(|f| f.to_lowercase() == cand.to_lowercase()) {
                return Some(mdir.join(f));
            }
        }
    }
    None
}

/// Which of the given (id, scanlator, name) chapters exist on disk. One directory read for all.
pub fn downloaded_set(mdir: &Path, chapters: &[(i64, String, String)]) -> HashSet<i64> {
    let files: HashSet<String> = listing(mdir).into_iter().map(|f| f.to_lowercase()).collect();
    chapters
        .iter()
        .filter(|(_, s, n)| {
            valid_chapter_names(s, n).iter().any(|x| {
                let x = x.to_lowercase();
                files.contains(&x) || files.contains(&format!("{x}.cbz"))
            })
        })
        .map(|c| c.0)
        .collect()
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
    let mut cmd = reqwest::blocking::Client::builder().timeout(std::time::Duration::from_secs(10)).build()
        .map_err(|e| anyhow!(e))?
        .get(url);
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
    if dest.exists() {
        std::fs::remove_dir_all(&dest)?;
    }
    std::fs::rename(&tmp, &dest)?;
    Ok(())
}

/// Downloads one anime episode with ffmpeg into `<mdir>/<dirname>_tmp/episode.mkv`, then rename into place.
pub fn download_episode(ffmpeg: &Path, video: &crate::source::VideoEntry, mdir: &Path, dirname: &str, prog: &Progress) -> Result<()> {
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
    if out.exists() && out.metadata().map(|m| m.len() > 0).unwrap_or(false) {
        // Resume path (video already fetched): subtitles were NOT fetched
        // yet on this pass — fetch them now with the freshly resolved
        // track URLs/headers so a retried job still ends up with sidecars.
        let _ = download_subtitle_sidecars(video, &tmp);
        prog.done.store(100, AO::SeqCst);
        prog.bytes_done.store(out.metadata().map(|m| m.len()).unwrap_or(0), AO::SeqCst);
        let dest = mdir.join(dirname);
        if dest.exists() {
            std::fs::remove_dir_all(&dest)?;
        }
        std::fs::rename(&tmp, &dest)?;
        return Ok(());
    }
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.arg("-y").arg("-i").arg(&video.url);
    for (k, v) in &video.headers {
        cmd.arg("-headers").arg(format!("{k}: {v}\r\n"));
    }
    // Extension-supplied ffmpeg args (Aniyomi `ffmpegStreamArgs`), filtered:
    // never let them override the input/output path or inject filters.
    for (k, v) in crate::source::filter_ffmpeg_args(&video.ffmpeg_args) {
        cmd.arg(&k);
        if !v.is_empty() {
            cmd.arg(&v);
        }
    }
    cmd.arg("-c").arg("copy").arg("-progress").arg("pipe:2").arg(&out);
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
    for line in reader.lines() {
        if prog.cancel.load(AO::SeqCst) {
            let _ = child.kill();
            return Err(anyhow!("cancelled"));
        }
        let Ok(line) = line else { break };
        if duration_us <= 0.0 {
            if let Some(d) = line.split("Duration:").nth(1) {
                let t = d.trim().split(',').next().unwrap_or("").trim();
                let parts: Vec<f64> = t.split(':').filter_map(|p| p.parse().ok()).collect();
                if parts.len() == 3 {
                    duration_us = ((parts[0] * 3600.0) + (parts[1] * 60.0) + parts[2]) * 1_000_000.0;
                }
            }
        }
        if let Some(v) = line.strip_prefix("total_size=") {
            if let Ok(b) = v.trim().parse::<u64>() {
                if b > last_bytes.get() {
                    last_bytes.set(b);
                }
                prog.bytes_done.store(last_bytes.get(), AO::SeqCst);
            }
        }
        if let Some(v) = line.strip_prefix("out_time_ms=") {
            if let Ok(us) = v.trim().parse::<f64>() {
                if duration_us > 0.0 {
                    let pct = ((us / duration_us) * 100.0) as usize;
                    last_pct = pct.clamp(last_pct, 99);
                } else {
                    last_pct = (last_pct + 1).min(97);
                }
                prog.done.store(last_pct, AO::SeqCst);
            }
        }
    }
    let status = child.wait()?;
    if !status.success() {
        return Err(anyhow!("ffmpeg failed to download the episode"));
    }
    if prog.cancel.load(AO::SeqCst) {
        return Err(anyhow!("cancelled"));
    }
    prog.done.store(100, AO::SeqCst);
    prog.bytes_done.store(last_bytes.get(), AO::SeqCst);
    // Subtitle sidecars next to the video (Aniyomi downloads keep subs beside
    // the episode file so offline mpv picks them up by name/lang). Sent with
    // the video's headers + retries — header-less fetches 403 on gated CDNs
    // and previously left every download subtitle-less.
    let _ = download_subtitle_sidecars(video, &tmp);
    let dest = mdir.join(dirname);
    if dest.exists() {
        std::fs::remove_dir_all(&dest)?;
    }
    std::fs::rename(&tmp, &dest)?;
    Ok(())
}

/// One downloaded series found on disk: source folder name, series folder name, chapter count.
#[derive(Debug, Clone, PartialEq)]
pub struct OnDiskSeries {
    pub source_dir: String,
    pub title_dir: String,
    pub chapters: usize,
}

fn has_images(path: &Path) -> bool {
    listing(path).iter().any(|n| is_image(n) && !n.ends_with(".part"))
}

fn has_text(path: &Path) -> bool {
    path.join(TEXT_FILE).exists() && path.join(TEXT_FILE).metadata().map(|m| m.len() > 0).unwrap_or(false)
}

fn has_video(path: &Path) -> bool {
    listing(path).iter().any(|n| is_video_file(n))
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
        has_images(path) || has_text(path) || has_video(path)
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
    let l = name.to_lowercase();
    ["jpg", "jpeg", "png", "webp", "gif", "bmp", "avif"].iter().any(|e| l.ends_with(&format!(".{e}")))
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
    let mut ar = zip::ZipArchive::new(std::fs::File::open(zip_path)?)?;
    let mut f = ar.by_name(entry)?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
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

/// Fetches one page image. When `prog` is given, the response's
/// Content-Length is added to the job's byte total up front (so the MB
/// display can show "done / total") and bytes are counted as they stream
/// in (so a single large page still moves the MB counter).
fn fetch(url: &str, prog: Option<&Progress>) -> Result<Vec<u8>> {
    let mut last = anyhow!("no attempt");
    for _ in 0..3 {
        let attempt: Result<Vec<u8>> = (|| {
            let mut resp = client().get(url).send()?.error_for_status()?;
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
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Ok(buf)
        })();
        match attempt {
            Ok(b) if !b.is_empty() => return Ok(b),
            Ok(_) => last = anyhow!("empty image"),
            Err(e) => last = e,
        }
        std::thread::sleep(std::time::Duration::from_millis(600));
    }
    Err(last)
}

fn page_exists(dir: &Path, n: usize) -> bool {
    let prefix = format!("{n:03}.");
    listing(dir).iter().any(|f| f.starts_with(&prefix) && !f.ends_with(".part"))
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

    let next = AtomicUsize::new(0);
    let err: Mutex<Option<String>> = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| loop {
                if prog.cancel.load(AO::SeqCst) || err.lock().unwrap().is_some() {
                    break;
                }
                let i = next.fetch_add(1, AO::SeqCst);
                if i >= pages.len() {
                    break;
                }
                if page_exists(&tmp, i + 1) {
                    // Resumed page: count its on-disk bytes so the MB
                    // counter reflects what this job already has.
                    if let Ok(dir_entries) = std::fs::read_dir(&tmp) {
                        for e in dir_entries.flatten() {
                            let n = e.file_name().to_string_lossy().to_string();
                            if n.starts_with(&format!("{:03}.", i + 1)) && !n.ends_with(".part") {
                                if let Ok(m) = e.metadata() {
                                    prog.bytes_done.fetch_add(m.len(), AO::SeqCst);
                                    prog.bytes_total.fetch_add(m.len(), AO::SeqCst);
                                }
                            }
                        }
                    }
                    prog.done.fetch_add(1, AO::SeqCst);
                    continue;
                }
                let res = fetch(&pages[i], Some(prog)).and_then(|b| {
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
        std::fs::rename(&zip_tmp, mdir.join(format!("{dirname}.cbz")))?;
        std::fs::remove_dir_all(&tmp)?;
    } else {
        let dest = mdir.join(dirname);
        if dest.exists() {
            std::fs::remove_dir_all(&dest)?;
        }
        std::fs::rename(&tmp, &dest)?;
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
    }

    #[test]
    fn natural_sort() {
        let mut v = vec!["10.jpg", "2.jpg", "001.jpg"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["001.jpg", "2.jpg", "10.jpg"]);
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
