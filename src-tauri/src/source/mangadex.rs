//! Built-in native source backed by the public MangaDex API.
use super::*;
use serde_json::Value;

const API: &str = "https://api.mangadex.org";
const RATING: &str = "&contentRating[]=safe&contentRating[]=suggestive";

pub struct MangaDex;

fn parse_manga(v: &Value) -> MangaEntry {
    let id = jstr(&v["id"]);
    let a = &v["attributes"];
    let title = a["title"]["en"]
        .as_str()
        .or_else(|| a["title"].as_object().and_then(|o| o.values().next()).and_then(|x| x.as_str()))
        .unwrap_or("Untitled")
        .to_string();
    let (mut cover, mut author, mut artist) = (None, String::new(), String::new());
    for r in v["relationships"].as_array().into_iter().flatten() {
        match r["type"].as_str() {
            Some("cover_art") => {
                if let Some(f) = r["attributes"]["fileName"].as_str() {
                    cover = Some(format!("https://uploads.mangadex.org/covers/{id}/{f}.256.jpg"));
                }
            }
            Some("author") => author = jstr(&r["attributes"]["name"]),
            Some("artist") => artist = jstr(&r["attributes"]["name"]),
            _ => {}
        }
    }
    let genres = a["tags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["attributes"]["name"]["en"].as_str().map(String::from))
        .collect();
    // "related" relationships carry only the other manga's id here (no
    // attributes), so titles are resolved by `details()` below. Listing
    // responses leave this empty — the series page refresh fills it in.
    MangaEntry {
        key: id,
        title,
        cover,
        description: jstr(&a["description"]["en"]),
        author,
        artist,
        genres,
        status: jstr(&a["status"]),
        related: Vec::new(),
        season_number: -1.0,
    }
}

/// Titles of the manga linked to `key` through a "related" relationship
/// (sequels, spin-offs, adaptations…). Each id needs its own lookup because
/// relationship stubs carry no title; failures just drop that entry.
fn related_titles(key: &str) -> Vec<String> {
    let v = match get_json(&format!("{API}/manga/{key}")) {
        Ok(v) => v,
        Err(_) => return vec![],
    };
    let ids: Vec<String> = v["data"]["relationships"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["type"] == "related")
        .map(|r| jstr(&r["id"]))
        .filter(|i| !i.is_empty())
        .collect();
    let mut out = Vec::new();
    for rid in ids.into_iter().take(20) {
        if let Ok(rv) = get_json(&format!("{API}/manga/{rid}")) {
            let a = &rv["data"]["attributes"];
            let title = a["title"]["en"]
                .as_str()
                .or_else(|| a["title"].as_object().and_then(|o| o.values().next()).and_then(|x| x.as_str()))
                .unwrap_or("");
            if !title.is_empty() {
                out.push(title.to_string());
            }
        }
    }
    out
}

fn list(extra: &str, query: Option<&str>, page: u32) -> Result<Listing> {
    let off = (page.max(1) - 1) * 20;
    let url = format!(
        "{API}/manga?limit=20&offset={off}&includes[]=cover_art&hasAvailableChapters=true&availableTranslatedLanguage[]=en{RATING}{extra}"
    );
    let cookie = crate::webview::cookies_for_url(&url);
    let mut req = client().get(url);
    if let Some(cookie) = cookie {
        req = req.header("Cookie", cookie);
    }
    if let Some(q) = query {
        req = req.query(&[("title", q)]);
    }
    let v: Value = req.send()?.error_for_status()?.json()?;
    let items = v["data"].as_array().into_iter().flatten().map(parse_manga).collect();
    let total = v["total"].as_u64().unwrap_or(0);
    Ok((items, (off as u64 + 20) < total))
}

impl Source for MangaDex {
    fn popular(&self, page: u32) -> Result<Listing> {
        list("&order[followedCount]=desc", None, page)
    }
    fn latest(&self, page: u32) -> Result<Listing> {
        list("&order[latestUploadedChapter]=desc", None, page)
    }
    fn search(&self, q: &str, page: u32) -> Result<Listing> {
        list("&order[relevance]=desc", Some(q), page)
    }
    fn details(&self, key: &str) -> Result<MangaEntry> {
        let v = get_json(&format!(
            "{API}/manga/{key}?includes[]=cover_art&includes[]=author&includes[]=artist"
        ))?;
        let mut e = parse_manga(&v["data"]);
        e.related = related_titles(key);
        Ok(e)
    }
    fn chapters(&self, key: &str) -> Result<Vec<ChapterEntry>> {
        let mut out = Vec::new();
        let mut off = 0;
        loop {
            let v = get_json(&format!(
                "{API}/manga/{key}/feed?limit=500&offset={off}&translatedLanguage[]=en&order[volume]=desc&order[chapter]=desc&includes[]=scanlation_group&contentRating[]=safe&contentRating[]=suggestive&contentRating[]=erotica&contentRating[]=pornographic"
            ))?;
            let data = v["data"].as_array().cloned().unwrap_or_default();
            for c in &data {
                let a = &c["attributes"];
                if !a["externalUrl"].is_null() || a["pages"].as_u64() == Some(0) {
                    continue;
                }
                let (vol, ch, title) = (jstr(&a["volume"]), jstr(&a["chapter"]), jstr(&a["title"]));
                let mut name = String::new();
                if !vol.is_empty() {
                    name += &format!("Vol.{vol} ");
                }
                name += &if ch.is_empty() { "Oneshot".to_string() } else { format!("Ch.{ch}") };
                if !title.is_empty() {
                    name += &format!(" - {title}");
                }
                let scan = c["relationships"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|r| r["type"] == "scanlation_group")
                    .map(|r| jstr(&r["attributes"]["name"]))
                    .unwrap_or_default();
                out.push(ChapterEntry {
                    key: jstr(&c["id"]),
                    name,
                    number: ch.parse().unwrap_or(-1.0),
                    scanlator: scan,
                    date: parse_iso(a["publishAt"].as_str().unwrap_or("")),
                    page: String::new(),
                    filler: false,
                    preview_url: String::new(),
                });
            }
            off += 500;
            if data.len() < 500 || off >= v["total"].as_u64().unwrap_or(0) as usize {
                break;
            }
        }
        Ok(out)
    }
    fn pages(&self, _m: &str, ch: &str) -> Result<Vec<String>> {
        let v = get_json(&format!("{API}/at-home/server/{ch}"))?;
        let base = jstr(&v["baseUrl"]);
        let hash = jstr(&v["chapter"]["hash"]);
        Ok(v["chapter"]["data"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| format!("{base}/data/{hash}/{}", jstr(f)))
            .collect())
    }
}
