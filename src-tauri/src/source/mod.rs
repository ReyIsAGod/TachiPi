//! Source abstraction mirroring Tachiyomi's `CatalogueSource`.
use anyhow::Result;
use std::sync::OnceLock;

pub mod aniyomi;
pub mod lnreader;
pub mod mangadex;
pub mod suwayomi;

/// Series kind derived from the source-id prefix (no `kind` column needed):
/// `lnreader:<pluginId>` → light novel, `anime:<sid>` → anime, everything else
/// (MangaDex, `tachidesk:` extensions) → manga.
pub fn kind_of(source_id: &str) -> &'static str {
    if source_id.starts_with("lnreader:") {
        "novel"
    } else if source_id.starts_with("anime:") {
        "anime"
    } else {
        "manga"
    }
}

/// Percent-encode a string for use as a single URL path segment (the loopback
/// image route carries the target URL encoded this way).
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[derive(Clone, Debug, Default)]
pub struct MangaEntry {
    pub key: String,
    pub title: String,
    pub cover: Option<String>,
    pub description: String,
    pub author: String,
    pub artist: String,
    pub genres: Vec<String>,
    pub status: String,
    /// Titles of related series (sequels/spin-offs/adaptations…). Sourced from
    /// structured relationships (MangaDex) or parsed out of the description text
    /// some extensions use ("Related Series: …"). Titles only — the frontend
    /// searches for them, which works across every source.
    pub related: Vec<String>,
    /// `SAnime.season_number` (Aniyomi): season grouping hint; -1 = none.
    pub season_number: f64,
}

#[derive(Clone, Debug, Default)]
pub struct ChapterEntry {
    pub key: String,
    pub name: String,
    pub number: f64,
    pub scanlator: String,
    pub date: i64,
    /// Paginated-list continuation token (LNReader `parsePage`); empty = last page.
    #[allow(dead_code)]
    pub page: String,
    /// `SEpisode.fillermark` (Aniyomi): filler episode badge.
    pub filler: bool,
    /// `SEpisode.preview_url` (Aniyomi): episode preview thumbnail.
    pub preview_url: String,
}

#[derive(Clone, Debug)]
pub struct SourceInfo {
    pub id: String,
    pub name: String,
    pub lang: String,
    pub latest: bool,
    pub nsfw: bool,
    /// Owning extension package for installable sources (LN plugin id or
    /// Aniyomi APK pkg); "" for built-ins — drives the per-source uninstall
    /// button in Browse → Sources.
    pub ext_pkg: String,
    /// Anime sources only: the extension server has no anime host, so this
    /// source is installed but cannot browse/play yet. The frontend shows
    /// installed anime sources with a "needs server" badge instead of
    /// hiding them (hiding made installs look lost). False for everything
    /// else. Not persisted — recomputed on every `load_sources_blocking`.
    pub needs_server: bool,
}

pub type Listing = (Vec<MangaEntry>, bool);

/// Chapter lists must be returned newest-first.
pub trait Source: Send + Sync {
    fn popular(&self, page: u32) -> Result<Listing>;
    fn latest(&self, page: u32) -> Result<Listing>;
    fn search(&self, query: &str, page: u32) -> Result<Listing>;
    fn details(&self, key: &str) -> Result<MangaEntry>;
    /// Re-resolve a series after its stored key stops working (Suwayomi deletes uncached
    /// rows, stranding the old key). Default: no recovery.
    fn resolve_by_title(&self, _title: &str) -> Result<Option<MangaEntry>> {
        Ok(None)
    }
    fn chapters(&self, key: &str) -> Result<Vec<ChapterEntry>>;
    /// Absolute, directly fetchable image URLs.
    fn pages(&self, manga_key: &str, chapter_key: &str) -> Result<Vec<String>>;

    // ---- text (light-novel) seam: novel sources override these ----
    fn is_text(&self) -> bool {
        false
    }
    fn chapter_text(&self, _manga_key: &str, _chapter_key: &str) -> Result<String> {
        Err(anyhow::anyhow!("source has no text chapters"))
    }
    /// Base URL chapter-relative links/images resolve against (plugin `site`).
    fn site_base(&self) -> String {
        String::new()
    }

    // ---- video (anime) seam: anime sources override these ----
    // Mirrors Aniyomi's two-step extraction (lib 16+): an episode page lists
    // hosters, each hoster resolves to playable videos. Legacy single-stream
    // sources only override `episode_stream()`; the default `hosters()` wraps
    // it as one eager `no_hoster_list` pseudo-hoster, like Aniyomi does.
    fn is_video(&self) -> bool {
        false
    }
    fn episode_stream(&self, _manga_key: &str, _chapter_key: &str) -> Result<VideoEntry> {
        Err(anyhow::anyhow!("not a video source"))
    }
    fn hosters(&self, manga_key: &str, chapter_key: &str) -> Result<Vec<HosterEntry>> {
        let v = self.episode_stream(manga_key, chapter_key)?;
        Ok(vec![HosterEntry {
            url: String::new(),
            name: "no_hoster_list".into(),
            internal_data: String::new(),
            lazy: false,
            videos: Some(vec![v]),
        }])
    }
    /// Resolve one hoster's videos. `hoster.videos` already populated (eager
    /// hosters / `no_hoster_list`) short-circuits here.
    fn videos(&self, hoster: &HosterEntry) -> Result<Vec<VideoEntry>> {
        match &hoster.videos {
            Some(v) => Ok(v.clone()),
            None => Err(anyhow::anyhow!("hoster \"{}\" has no resolved videos", hoster.name)),
        }
    }
}

/// One embed/server for an episode (Aniyomi `Hoster`). `lazy` hosters are
/// placeholders: the user picks one, then `videos()` resolves them on demand.
/// `internal_data` is opaque extension state that round-trips back unchanged;
/// stream URLs are never persisted (they expire), so hosters/videos are
/// re-resolved at play/download time.
#[derive(Clone, Debug, Default)]
pub struct HosterEntry {
    pub url: String,
    pub name: String,
    pub internal_data: String,
    pub lazy: bool,
    pub videos: Option<Vec<VideoEntry>>,
}

/// One playable stream for an episode (Aniyomi `Video`): URL + required
/// headers + subtitle/audio tracks. Never persisted — stream URLs expire, so
/// they are re-resolved at play/download time.
#[derive(Clone, Debug, Default)]
pub struct VideoEntry {
    pub url: String,
    pub title: String,
    /// Height px (Aniyomi `Video.resolution`); 0 = unknown.
    pub resolution: i64,
    pub headers: Vec<(String, String)>,
    /// Extension-preferred stream (Aniyomi `Video.preferred`): picked first
    /// for playback/downloads, then highest resolution.
    pub preferred: bool,
    pub subtitle_tracks: Vec<TrackEntry>,
    pub audio_tracks: Vec<TrackEntry>,
    /// OP/ED/recap markers (Aniyomi `TimeStamp`): drives Skip buttons.
    pub timestamps: Vec<TsEntry>,
    /// Extension-supplied mpv options — always allowlist-filtered before use.
    pub mpv_args: Vec<(String, String)>,
    /// Extension-supplied ffmpeg options — always allowlist-filtered before use.
    pub ffmpeg_args: Vec<(String, String)>,
}

/// One skip marker inside a video (Aniyomi `TimeStamp`): seconds + kind
/// ("Opening" | "Ending" | "Recap" | "MixedOp" | "Other").
#[derive(Clone, Debug, Default)]
pub struct TsEntry {
    pub start: i64,
    pub end: i64,
    pub name: String,
    pub kind: String,
}

/// Picks the stream to play/download from one hoster's videos: Aniyomi order
/// is `preferred` first, then highest resolution, then list order. Videos
/// with an empty URL (unresolved embed pages) are skipped.
#[allow(dead_code)] // both call sites now use pick_video_pref; kept as the "auto" baseline
pub fn pick_video(videos: &[VideoEntry]) -> Option<&VideoEntry> {
    pick_video_pref(videos, "auto")
}

/// Like `pick_video`, but honours a Sub/Dub audio preference ("sub" | "dub"
/// | "auto"). AniWave-style hosters expose Sub and Dub as separate videos
/// distinguished only by `videoTitle` ("Sub - 1080p" / "Dub - 1080p") with
/// `preferred=false` and no resolution — preference matching on the title
/// (case-insensitive substring at a word boundary-ish: title starts with or
/// contains " sub"/" dub") runs BEFORE the preferred/resolution order, so a
/// user who asked for Subs never silently gets the Dub variant (the old
/// default downloaded Dubs). Unmatched preference falls back to `pick_video`.
pub fn pick_video_pref<'a>(videos: &'a [VideoEntry], pref: &str) -> Option<&'a VideoEntry> {
    let want = match pref.trim().to_lowercase().as_str() {
        "sub" => Some("sub"),
        "dub" => Some("dub"),
        _ => None,
    };
    let playable: Vec<&VideoEntry> = videos.iter().filter(|v| !v.url.is_empty()).collect();
    if let Some(w) = want {
        let hit = playable.iter().find(|v| {
            let t = v.title.to_lowercase();
            t == w
                || t.starts_with(&format!("{w} "))
                || t.starts_with(&format!("{w} -"))
                || t.starts_with(&format!("{w}:"))
                || (w == "sub" && (t.starts_with("subtitle") || t.starts_with("subbed")))
                || t.contains(&format!(" {w} "))
                || t.contains(&format!(" {w} -"))
                || t.contains(&format!(" {w}:"))
                || (w == "sub" && (t.contains(" subtitle") || t.contains(" subbed")))
        });
        if let Some(v) = hit {
            return Some(*v);
        }
    }
    playable.iter().find(|v| v.preferred).copied().or_else(|| {
        playable
            .iter()
            .max_by_key(|v| v.resolution)
            .copied()
            .or_else(|| playable.first().copied())
    })
}

/// Filters extension-supplied mpv `key=value` pairs to a safe allowlist.
/// Aniyomi applies `mpvArgs` as-is; we must not — they can run scripts, open
/// IPC servers, or write files. Dropped keys are logged by callers if wanted.
pub fn filter_mpv_args(args: &[(String, String)]) -> Vec<(String, String)> {
    const DENY_EXACT: &[&str] = &[
        "script", "scripts", "input-ipc-server", "config", "include", "o", "demuxer-lavf-allow-mime-type",
    ];
    args.iter()
        .filter(|(k, _)| {
            let k = k.trim().trim_start_matches('-').to_lowercase();
            !(DENY_EXACT.contains(&k.as_str())
                || k.starts_with("script")
                || k.starts_with("screenshot")
                || k.starts_with("dump-")
                || k.contains("input-ipc")
                || k.contains("output"))
        })
        .cloned()
        .collect()
}

/// Filters extension-supplied ffmpeg `(flag, value)` pairs. Only stream-selection
/// and codec-copy flags survive; anything that overrides the output path,
/// spawns filters/scripts, or writes side files is dropped.
pub fn filter_ffmpeg_args(args: &[(String, String)]) -> Vec<(String, String)> {
    const DENY: &[&str] = &[
        "-i", "-y", "-n", "-o", "-output", "-f", "-vf", "-af", "-filter_complex", "-filter:v", "-filter:a",
        "-filter", "-c:v", "-c:a", "-c", "-codec", "-map", "-shortest", "-progress", "-loglevel", "-v",
        "-autorotate", "-displaymatrix",
    ];
    args.iter()
        .filter(|(k, _)| {
            let k = k.trim().to_lowercase();
            !DENY.contains(&k.as_str()) && !k.starts_with("-filter")
        })
        .cloned()
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct TrackEntry {
    pub url: String,
    pub lang: String,
    pub title: String,
}

pub fn client() -> &'static reqwest::blocking::Client {
    static C: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .user_agent("TachiPi/0.1 (+desktop reader)")
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("http client")
    })
}

pub fn get_json(url: &str) -> Result<serde_json::Value> {
    Ok(client().get(url).send()?.error_for_status()?.json()?)
}

pub fn jstr(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        o => o.to_string(),
    }
}

/// `YYYY-MM-DDTHH:MM:SS...` -> unix seconds.
pub fn parse_iso(s: &str) -> i64 {
    if s.len() < 19 || !s.is_ascii() {
        return 0;
    }
    let n = |a: usize, l: usize| s[a..a + l].parse::<i64>().unwrap_or(0);
    let (y, m, d) = (n(0, 4), n(5, 2), n(8, 2));
    let (h, mi, se) = (n(11, 2), n(14, 2), n(17, 2));
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146097 + doe - 719468) * 86400 + h * 3600 + mi * 60 + se
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dates_roundtrip() {
        assert_eq!(parse_iso("2021-03-01T12:00:00+00:00"), 1614600000);
        assert_eq!(parse_iso("2024-02-29T00:00:00Z"), 1709164800);
    }

    #[test]
    fn mpv_args_are_denylisted() {
        let args: Vec<(String, String)> = [
            ("script", "/tmp/evil.lua"),
            ("input-ipc-server", "/tmp/sock"),
            ("screenshot-directory", "/tmp/shots"),
            ("dump-video", "/tmp/out.raw"),
            ("o", "/tmp/out.mkv"),
            ("config", "yes"),
            ("include", "/etc/passwd"),
            ("hr-seek", "yes"),
            ("alang", "jpn"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let kept: Vec<String> = filter_mpv_args(&args).into_iter().map(|(k, _)| k).collect();
        assert_eq!(kept, vec!["hr-seek".to_string(), "alang".to_string()]);
    }

    #[test]
    fn ffmpeg_args_are_denylisted() {
        let args: Vec<(String, String)> = [
            ("-vf", "scale=1280:720"),
            ("-i", "http://evil/x"),
            ("-y", ""),
            ("-map", "0:v"),
            ("-c:s", "srt"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let kept: Vec<String> = filter_ffmpeg_args(&args).into_iter().map(|(k, _)| k).collect();
        assert_eq!(kept, vec!["-c:s".to_string()]);
    }

    #[test]
    fn pick_video_prefers_flag_then_resolution() {
        let vid = |url: &str, res: i64, pref: bool| VideoEntry {
            url: url.into(),
            resolution: res,
            preferred: pref,
            ..Default::default()
        };
        let list = vec![vid("a", 720, false), vid("b", 1080, false), vid("c", 360, true), vid("", 2160, true)];
        assert_eq!(pick_video(&list).map(|v| v.url.as_str()), Some("c")); // preferred playable wins
        let list2 = vec![vid("a", 720, false), vid("b", 1080, false)];
        assert_eq!(pick_video(&list2).map(|v| v.url.as_str()), Some("b")); // highest resolution
        assert!(pick_video(&[vid("", 1080, true)]).is_none()); // empty URL never playable
        assert!(pick_video(&[]).is_none());
    }

    /// AniWave shape: Sub/Dub variants distinguished only by title, neither
    /// preferred, no resolution. The audio preference must select correctly
    /// (the old code defaulted to whatever came first — Dub).
    #[test]
    fn pick_video_pref_matches_sub_dub_titles() {
        let vid = |url: &str, title: &str| VideoEntry { url: url.into(), title: title.into(), ..Default::default() };
        let list = vec![vid("dub-low", "Dub - 720p"), vid("sub-hi", "Sub - 1080p")];
        assert_eq!(pick_video_pref(&list, "sub").map(|v| v.url.as_str()), Some("sub-hi"));
        assert_eq!(pick_video_pref(&list, "dub").map(|v| v.url.as_str()), Some("dub-low"));
        // "auto" keeps the historical order (resolution tie → last wins).
        assert_eq!(pick_video_pref(&list, "auto").map(|v| v.url.as_str()), Some("sub-hi"));
        // Case-insensitive + " Subtitle" style titles.
        let list2 = vec![vid("a", "1080p Dub"), vid("b", "1080p Subtitle")];
        assert_eq!(pick_video_pref(&list2, "sub").map(|v| v.url.as_str()), Some("b"));
        // No matching title falls back to preferred/resolution order
        // (resolution tie → last wins, the pre-existing pick_video behavior).
        let list3 = vec![vid("a", "Hoster1"), vid("b", "Hoster2")];
        assert_eq!(pick_video_pref(&list3, "sub").map(|v| v.url.as_str()), Some("b"));
        // Empty-URL Sub variant never wins over a playable Dub.
        let list4 = vec![vid("", "Sub - 1080p"), vid("d", "Dub - 1080p")];
        assert_eq!(pick_video_pref(&list4, "sub").map(|v| v.url.as_str()), Some("d"));
    }
}
