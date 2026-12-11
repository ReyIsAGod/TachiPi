//! Source abstraction mirroring Tachiyomi's `CatalogueSource`.
use anyhow::Result;
use std::sync::OnceLock;

pub mod jellyfin;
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
}

#[derive(Clone, Debug)]
pub struct SourceInfo {
    pub id: String,
    pub name: String,
    pub lang: String,
    pub latest: bool,
    pub nsfw: bool,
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
    fn is_video(&self) -> bool {
        false
    }
    fn episode_stream(&self, _manga_key: &str, _chapter_key: &str) -> Result<VideoEntry> {
        Err(anyhow::anyhow!("not a video source"))
    }
}

/// One playable stream for an episode (Aniyomi `Video`): URL + required
/// headers + subtitle/audio tracks. Never persisted — stream URLs expire, so
/// they are re-resolved at play/download time.
#[derive(Clone, Debug, Default)]
pub struct VideoEntry {
    pub url: String,
    pub title: String,
    pub headers: Vec<(String, String)>,
    pub subtitle_tracks: Vec<TrackEntry>,
    pub audio_tracks: Vec<TrackEntry>,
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
}
