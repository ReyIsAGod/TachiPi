//! LNReader source adapter: maps a hosted JS plugin (ln-host sidecar) onto
//! the `Source` trait. `parseNovel` returns details + chapters in one call;
//! the sidecar caches it briefly so `details`/`chapters` don't scrape twice.
use super::{jstr, parse_iso, ChapterEntry, Listing, MangaEntry, Source};
use anyhow::{anyhow, Result};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

pub struct LnReader {
    pub base: String,
    pub token: String,
    pub plugin_id: String,
    pub site: String,
}

impl LnReader {
    pub fn new(base: &str, token: &str, plugin_id: &str, site: &str) -> Arc<Self> {
        Arc::new(Self {
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
            plugin_id: plugin_id.to_string(),
            site: site.to_string(),
        })
    }

    fn invoke(&self, method: &str, args: Value) -> Result<Value> {
        // Shared client (was rebuilt per invoke — every LN browse/details/
        // chapters call, and chapters paginates up to 20 invokes).
        static C: std::sync::OnceLock<reqwest::blocking::Client> = std::sync::OnceLock::new();
        let client = C.get_or_init(|| {
            reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(180))
                .connect_timeout(Duration::from_secs(10))
                .build()
                .expect("http client")
        });
        let mut req = client.post(format!("{}/invoke", self.base)).json(&serde_json::json!({
            "pluginId": self.plugin_id,
            "method": method,
            "args": args,
        }));
        if !self.token.is_empty() {
            req = req.header("Authorization", format!("Bearer {}", self.token));
        }
        let resp: Value = req.send()?.error_for_status()?.json()?;
        if let Some(err) = resp.get("error") {
            let code = err["code"].as_str().unwrap_or("");
            let msg = err["message"].as_str().unwrap_or("plugin error").lines().next().unwrap_or("plugin error");
            if code == "WebViewUnavailable" {
                return Err(anyhow!("{msg} Tip: open this source's WebView window from Browse → Sources (globe button), solve the check / log in there, then retry."));
            }
            return Err(anyhow!("{msg}"));
        }
        Ok(resp["ok"].clone())
    }

    fn resolve(&self, path: &str) -> String {
        if path.is_empty() {
            return String::new();
        }
        if path.starts_with("http://") || path.starts_with("https://") {
            return path.to_string();
        }
        if !self.site.is_empty() {
            if let Some(rest) = path.strip_prefix("//") {
                return format!("https://{rest}");
            }
            if path.starts_with('/') {
                if let Some(origin) = origin_of(&self.site) {
                    return format!("{origin}{path}");
                }
            }
            let base = if self.site.ends_with('/') { self.site.clone() } else { format!("{}/", self.site) };
            return format!("{base}{path}");
        }
        path.to_string()
    }

    fn item_to_entry(&self, it: &Value) -> MangaEntry {
        MangaEntry {
            key: jstr(&it["path"]),
            title: jstr(&it["name"]),
            cover: {
                let c = jstr(&it["cover"]);
                if c.is_empty() { None } else { Some(self.resolve(&c)) }
            },
            ..Default::default()
        }
    }

    fn parse_novel(&self, key: &str) -> Result<Value> {
        self.invoke("parseNovel", serde_json::json!([key]))
    }
}

fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split('/').next()?;
    Some(format!("{scheme}://{host}"))
}

fn chapter_item(c: &Value) -> ChapterEntry {
    let name = jstr(&c["name"]);
    let scanlator = match &c["scanlator"] {
        Value::Array(a) => a.iter().map(|v| jstr(v)).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", "),
        v => jstr(v),
    };
    let number = c["chapterNumber"].as_f64().unwrap_or_else(|| crate::db::chapter_number_from_name(&name));
    ChapterEntry {
        key: jstr(&c["path"]),
        name,
        number,
        scanlator,
        date: parse_release_time(&jstr(&c["releaseTime"])),
        page: jstr(&c["page"]),
        filler: false,
        preview_url: String::new(),
    }
}

/// LNReader `releaseTime` is usually ISO-8601; a few plugins emit unix seconds
/// or "3 hours ago" style strings (handled best-effort, else 0).
pub fn parse_release_time(s: &str) -> i64 {
    let s = s.trim();
    if s.is_empty() {
        return 0;
    }
    if let Ok(n) = s.parse::<i64>() {
        if n > 100_000_000_000 {
            return n / 1000;
        }
        if n > 0 {
            return n;
        }
    }
    let iso = parse_iso(s);
    if iso > 0 {
        return iso;
    }
    let lower = s.to_lowercase();
    let now = crate::db::now();
    let num: String = lower.chars().take_while(|c| c.is_ascii_digit()).collect();
    if let Ok(n) = num.parse::<i64>() {
        let unit = if lower.contains("min") {
            60
        } else if lower.contains("hour") {
            3600
        } else if lower.contains("day") {
            86400
        } else if lower.contains("week") {
            604800
        } else if lower.contains("month") {
            2592000
        } else if lower.contains("year") {
            31536000
        } else {
            0
        };
        if unit > 0 && lower.contains("ago") {
            return now - n * unit;
        }
    }
    0
}

impl LnReader {
    fn chapters_from(&self, novel: &Value) -> Vec<ChapterEntry> {
        let mut out: Vec<ChapterEntry> = novel["chapters"].as_array().cloned().unwrap_or_default().iter().map(chapter_item).collect();
        let novel_path = jstr(&novel["path"]);
        let mut seen: std::collections::HashSet<String> = out.iter().map(|c| c.key.clone()).collect();
        let mut guard = 0;
        while guard < 20 {
            guard += 1;
            let page = out.last().map(|c| c.page.clone()).unwrap_or_default();
            if page.is_empty() {
                break;
            }
            let Ok(more) = self.invoke("parsePage", serde_json::json!([novel_path, page])) else { break };
            let arr = more["chapters"].as_array().cloned().unwrap_or_default();
            if arr.is_empty() {
                break;
            }
            let mut added = 0;
            for c in &arr {
                let e = chapter_item(c);
                if seen.insert(e.key.clone()) {
                    out.push(e);
                    added += 1;
                }
            }
            if added == 0 {
                break;
            }
        }
        if out.len() > 1 {
            let first = out.first().map(|c| c.number).unwrap_or(-1.0);
            let last = out.last().map(|c| c.number).unwrap_or(-1.0);
            if first >= 0.0 && last >= 0.0 && first < last {
                out.reverse();
            }
        }
        out
    }
}


impl Source for LnReader {
    fn popular(&self, page: u32) -> Result<Listing> {
        let v = self.invoke("popularNovels", serde_json::json!([page, { "showLatestNovels": false }]))?;
        let items: Vec<MangaEntry> = v.as_array().cloned().unwrap_or_default().iter().map(|it| self.item_to_entry(it)).collect();
        let has_next = !items.is_empty();
        Ok((items, has_next))
    }

    fn latest(&self, page: u32) -> Result<Listing> {
        let v = self.invoke("popularNovels", serde_json::json!([page, { "showLatestNovels": true }]))?;
        let items: Vec<MangaEntry> = v.as_array().cloned().unwrap_or_default().iter().map(|it| self.item_to_entry(it)).collect();
        let has_next = !items.is_empty();
        Ok((items, has_next))
    }

    fn search(&self, query: &str, page: u32) -> Result<Listing> {
        let v = self.invoke("searchNovels", serde_json::json!([query, page]))?;
        let items: Vec<MangaEntry> = v.as_array().cloned().unwrap_or_default().iter().map(|it| self.item_to_entry(it)).collect();
        let has_next = !items.is_empty();
        Ok((items, has_next))
    }

    fn details(&self, key: &str) -> Result<MangaEntry> {
        let novel = self.parse_novel(key)?;
        let genres_raw = jstr(&novel["genres"]);
        let genres: Vec<String> = genres_raw.split(',').map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).collect();
        let cover = {
            let c = jstr(&novel["cover"]);
            if c.is_empty() { None } else { Some(self.resolve(&c)) }
        };
        Ok(MangaEntry {
            key: jstr(&novel["path"]),
            title: jstr(&novel["name"]),
            cover,
            description: jstr(&novel["summary"]),
            author: jstr(&novel["author"]),
            artist: jstr(&novel["artist"]),
            genres,
            status: status_string(&novel["status"]),
            related: vec![],
            season_number: -1.0,
        })
    }

    fn resolve_by_title(&self, title: &str) -> Result<Option<MangaEntry>> {
        let v = self.invoke("searchNovels", serde_json::json!([title, 1]))?;
        let arr = v.as_array().cloned().unwrap_or_default();
        let want = crate::downloads::valid_filename(title).to_lowercase();
        for it in &arr {
            let e = self.item_to_entry(it);
            if crate::downloads::valid_filename(&e.title).to_lowercase() == want {
                return Ok(Some(e));
            }
        }
        Ok(None)
    }

    fn chapters(&self, key: &str) -> Result<Vec<ChapterEntry>> {
        let novel = self.parse_novel(key)?;
        Ok(self.chapters_from(&novel))
    }

    fn pages(&self, _manga_key: &str, _chapter_key: &str) -> Result<Vec<String>> {
        Err(anyhow!("novel source has no image pages — use chapter text"))
    }

    fn is_text(&self) -> bool {
        true
    }

    fn chapter_text(&self, _manga_key: &str, chapter_key: &str) -> Result<String> {
        let v = self.invoke("parseChapter", serde_json::json!([chapter_key]))?;
        Ok(v.as_str().unwrap_or_default().to_string())
    }

    fn site_base(&self) -> String {
        self.site.clone()
    }
}

fn status_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => match n.as_i64() {
            Some(0) => "Unknown".into(),
            Some(1) => "Ongoing".into(),
            Some(2) => "Completed".into(),
            Some(3) => "Licensed".into(),
            Some(4) => "Publishing finished".into(),
            Some(5) => "Cancelled".into(),
            Some(6) => "On hiatus".into(),
            _ => n.to_string(),
        },
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chapter_mapping() {
        let c = serde_json::json!({"name":"Chapter 12.5: Test","path":"/novel/ch-12-5","chapterNumber":12.5,"releaseTime":"2024-01-02T03:04:05Z","scanlator":["A","B"]});
        let e = chapter_item(&c);
        assert_eq!(e.key, "/novel/ch-12-5");
        assert_eq!(e.number, 12.5);
        assert_eq!(e.scanlator, "A, B");
        assert_eq!(e.date, parse_iso("2024-01-02T03:04:05Z"));
    }

    #[test]
    fn release_time_formats() {
        assert_eq!(parse_release_time("2024-02-29T00:00:00Z"), 1709164800);
        assert_eq!(parse_release_time("1709164800000"), 1709164800);
        assert!(parse_release_time("3 days ago") > 0);
        assert_eq!(parse_release_time(""), 0);
        assert_eq!(parse_release_time("whenever"), 0);
    }

    #[test]
    fn status_numbers() {
        assert_eq!(status_string(&serde_json::json!(1)), "Ongoing");
        assert_eq!(status_string(&serde_json::json!("Completed")), "Completed");
    }
}
