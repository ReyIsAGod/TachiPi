//! Jellyfin native anime source (Phase-1 native source per `anime.md`).
//! Series are Jellyfin `Series` items; episodes are `Episode` children.
//! Streams resolve fresh at play/download time (signed URLs expire).
use super::{jstr, percent_encode, ChapterEntry, Listing, MangaEntry, Source, TrackEntry, VideoEntry};
use anyhow::{anyhow, Result};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct JellyfinConfig {
    pub base: String,
    pub api_key: String,
    pub user_id: String,
}

pub struct Jellyfin {
    pub cfg: JellyfinConfig,
}

impl Jellyfin {
    pub fn new(cfg: JellyfinConfig) -> Arc<Self> {
        Arc::new(Self { cfg })
    }

    fn client(&self) -> Result<reqwest::blocking::Client> {
        Ok(reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(60))
            .connect_timeout(Duration::from_secs(10))
            .build()?)
    }

    fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        let mut url = reqwest::Url::parse(&format!("{}{}", self.cfg.base.trim_end_matches('/'), path))?;
        {
            let mut pairs = url.query_pairs_mut();
            if !self.cfg.api_key.is_empty() {
                pairs.append_pair("api_key", &self.cfg.api_key);
            }
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
        }
        let mut req = self.client()?.get(url);
        if !self.cfg.api_key.is_empty() {
            req = req.header("X-Emby-Token", &self.cfg.api_key);
        }
        Ok(req.send()?.error_for_status()?.json()?)
    }

    fn image_url(&self, item_id: &str, image_type: &str) -> String {
        format!("{}/Items/{}/Images/{}?api_key={}", self.cfg.base.trim_end_matches('/'), percent_encode(item_id), image_type, percent_encode(&self.cfg.api_key))
    }

    fn item_entry(&self, it: &Value) -> MangaEntry {
        let id = jstr(&it["Id"]);
        let genres = it["Genres"].as_array().map(|a| a.iter().map(jstr).filter(|s| !s.is_empty()).collect()).unwrap_or_default();
        let status = match it["Status"].as_str() {
            Some("Continuing") => "Ongoing",
            Some("Ended") => "Completed",
            Some(s) => s,
            None => "",
        };
        MangaEntry {
            key: id.clone(),
            title: jstr(&it["Name"]),
            cover: if id.is_empty() { None } else { Some(self.image_url(&id, "Primary")) },
            description: jstr(&it["Overview"]),
            author: String::new(),
            artist: String::new(),
            genres,
            status: status.to_string(),
            related: vec![],
        }
    }

    fn items(&self, params: Vec<(&'static str, String)>) -> Result<Vec<Value>> {
        let mut q: Vec<(&str, String)> = vec![
            ("IncludeItemTypes", "Series".into()),
            ("EnableUserData", "false".into()),
        ];
        q.extend(params.iter().map(|(k, v)| (*k, v.clone())));
        let v = self.get("/Items", &q)?;
        Ok(v["Items"].as_array().cloned().unwrap_or_default())
    }
}

impl Source for Jellyfin {
    fn popular(&self, page: u32) -> Result<Listing> {
        let start = ((page.max(1) - 1) * 40) as usize;
        let items = self.items(vec![("SortBy", "DateCreated,SortName".into()), ("SortOrder", "Descending".into()), ("StartIndex", start.to_string()), ("Limit", "40".into())])?;
        let has_next = items.len() >= 40;
        Ok((items.iter().map(|it| self.item_entry(it)).collect(), has_next))
    }

    fn latest(&self, page: u32) -> Result<Listing> {
        let start = ((page.max(1) - 1) * 40) as usize;
        let items = self.items(vec![("SortBy", "DateLastContentAdded,SortName".into()), ("SortOrder", "Descending".into()), ("StartIndex", start.to_string()), ("Limit", "40".into())])?;
        let has_next = items.len() >= 40;
        Ok((items.iter().map(|it| self.item_entry(it)).collect(), has_next))
    }

    fn search(&self, query: &str, page: u32) -> Result<Listing> {
        let start = ((page.max(1) - 1) * 40) as usize;
        let items = self.items(vec![("SearchTerm", query.to_string()), ("SortBy", "SortName".into()), ("StartIndex", start.to_string()), ("Limit", "40".into())])?;
        let has_next = items.len() >= 40;
        Ok((items.iter().map(|it| self.item_entry(it)).collect(), has_next))
    }

    fn details(&self, key: &str) -> Result<MangaEntry> {
        let v = self.get(&format!("/Items/{}", percent_encode(key)), &[])?;
        Ok(self.item_entry(&v))
    }

    fn resolve_by_title(&self, title: &str) -> Result<Option<MangaEntry>> {
        let items = self.items(vec![("SearchTerm", title.to_string())])?;
        let want = crate::downloads::valid_filename(title).to_lowercase();
        for it in &items {
            let e = self.item_entry(it);
            if crate::downloads::valid_filename(&e.title).to_lowercase() == want {
                return Ok(Some(e));
            }
        }
        Ok(None)
    }

    fn chapters(&self, key: &str) -> Result<Vec<ChapterEntry>> {
        let q: Vec<(&str, String)> = vec![
            ("ParentId", key.to_string()),
            ("Recursive", "true".into()),
            ("IncludeItemTypes", "Episode".into()),
            ("SortBy", "ParentIndexNumber,IndexNumber,SortName".into()),
            ("EnableUserData", "false".into()),
        ];
        let v = self.get("/Items", &q)?;
        let arr = v["Items"].as_array().cloned().unwrap_or_default();
        let mut out: Vec<ChapterEntry> = arr
            .iter()
            .map(|ep| {
                let season = ep["ParentIndexNumber"].as_i64().unwrap_or(1);
                let number = ep["IndexNumber"].as_f64().unwrap_or(-1.0);
                let name = {
                    let n = jstr(&ep["Name"]);
                    if n.is_empty() {
                        format!("S{season} E{}", ep["IndexNumber"].as_i64().unwrap_or(0))
                    } else {
                        n
                    }
                };
                let date = ep["PremiereDate"].as_str().map(super::parse_iso).unwrap_or(0);
                ChapterEntry {
                    key: jstr(&ep["Id"]),
                    name,
                    number,
                    scanlator: format!("Season {season}"),
                    date,
                    page: String::new(),
                }
            })
            .collect();
        // Jellyfin returns series order (oldest first); TachiPi wants newest-first.
        if out.len() > 1 {
            let first = out.first().map(|c| c.number).unwrap_or(-1.0);
            let last = out.last().map(|c| c.number).unwrap_or(-1.0);
            if first < last {
                out.reverse();
            }
        }
        Ok(out)
    }

    fn pages(&self, _manga_key: &str, _chapter_key: &str) -> Result<Vec<String>> {
        Err(anyhow!("video source — use episode streams"))
    }

    fn is_video(&self) -> bool {
        true
    }

    fn episode_stream(&self, _manga_key: &str, chapter_key: &str) -> Result<VideoEntry> {
        let base = self.cfg.base.trim_end_matches('/');
        let media_sources = self.get(&format!("/Items/{}/PlaybackInfo", percent_encode(chapter_key)), &[])?;
        let sources = media_sources["MediaSources"].as_array().cloned().unwrap_or_default();
        let src = sources.first().cloned().unwrap_or_else(|| serde_json::json!({}));
        let media_source_id = jstr(&src["Id"]);
        let mut url = format!(
            "{base}/Videos/{}/stream?api_key={}",
            percent_encode(chapter_key),
            percent_encode(&self.cfg.api_key)
        );
        if !media_source_id.is_empty() {
            url.push_str(&format!("&MediaSourceId={}", percent_encode(&media_source_id)));
        }
        if !self.cfg.user_id.is_empty() {
            url.push_str(&format!("&UserId={}", percent_encode(&self.cfg.user_id)));
        }
        let mut subtitle_tracks = vec![];
        let mut audio_tracks = vec![];
        if let Some(streams) = src["MediaStreams"].as_array() {
            for s in streams {
                let t = TrackEntry { url: String::new(), lang: jstr(&s["Language"]), title: jstr(&s["DisplayTitle"]) };
                match s["Type"].as_str() {
                    Some("Subtitle") => subtitle_tracks.push(t),
                    Some("Audio") => audio_tracks.push(t),
                    _ => {}
                }
            }
        }
        Ok(VideoEntry {
            url,
            title: jstr(&src["Name"]),
            headers: vec![("X-Emby-Token".into(), self.cfg.api_key.clone())],
            subtitle_tracks,
            audio_tracks,
        })
    }
}
