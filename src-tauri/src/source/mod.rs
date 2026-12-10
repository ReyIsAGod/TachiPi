//! Source abstraction mirroring Tachiyomi's `CatalogueSource`.
use anyhow::Result;
use std::sync::OnceLock;

pub mod mangadex;
pub mod suwayomi;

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
    fn name(&self) -> String;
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

pub fn fmt_date(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let z = ts.div_euclid(86400) + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dates_roundtrip() {
        let ts = parse_iso("2021-03-01T12:00:00+00:00");
        assert_eq!(ts, 1614600000);
        assert_eq!(fmt_date(ts), "2021-03-01");
        assert_eq!(fmt_date(parse_iso("2024-02-29T00:00:00Z")), "2024-02-29");
    }
}
