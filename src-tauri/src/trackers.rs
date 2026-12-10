//! Reading-progress trackers: AniList and MyAnimeList.
//!
//! Both are token-based: paste an access token (created once at the service's
//! developer settings) into Settings; the app never sees your password and there
//! is no OAuth redirect dance. The token is stored in the local settings table.
//!
//! Mapping a series to a tracker entry is manual-first: search by title, pick the
//! result, and the remote id is stored per series. Once linked, reading progress
//! is reported automatically, and the tracker can be searched again at any time
//! to fix a wrong match.
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::sync::OnceLock;

pub const ANILIST: &str = "anilist";
pub const MAL: &str = "mal";
pub const KITSU: &str = "kitsu";

pub fn services() -> [(&'static str, &'static str); 3] {
    [(ANILIST, "AniList"), (MAL, "MyAnimeList"), (KITSU, "Kitsu")]
}

/// Kitsu JSON:API helper (Bearer token).
fn kitsu(token: &str, method: reqwest::Method, path: &str, body: Option<Value>) -> Result<Value> {
    let mut req = http()
        .request(method, format!("https://kitsu.io/api/edge{path}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/vnd.api+json");
    if let Some(b) = body {
        req = req.json(&b);
    }
    Ok(req.send()?.error_for_status()?.json()?)
}

/// A tracker search hit.
#[derive(Clone, Debug, Default)]
pub struct Hit {
    pub id: String,
    pub title: String,
    pub cover: Option<String>,
    pub chapters: i64,
}

/// One linked entry's progress as reported by the tracker.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub chapters_read: i64,
    pub score: i64,
    pub status: String,
    pub remote_title: String,
}

fn http() -> &'static reqwest::blocking::Client {
    static C: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .user_agent("TachiPi/0.1")
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("http client")
    })
}

fn jstr(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        o => o.to_string(),
    }
}

/// AniList GraphQL.
fn anilist(token: &str, query: &str, vars: Value) -> Result<Value> {
    let resp: Value = http()
        .post("https://graphql.anilist.co")
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({ "query": query, "variables": vars }))
        .send()?
        .error_for_status()?
        .json()?;
    if let Some(errs) = resp.get("errors").and_then(|e| e.as_array()).filter(|e| !e.is_empty()) {
        return Err(anyhow!(errs[0]["message"].as_str().unwrap_or("AniList error").to_string()));
    }
    Ok(resp["data"].clone())
}

/// MyAnimeList REST v2.
fn mal(token: &str, method: reqwest::Method, path: &str, json_body: Option<Value>) -> Result<Value> {
    let mut req = http()
        .request(method, format!("https://api.myanimelist.net{path}"))
        .header("Authorization", format!("Bearer {token}"));
    if let Some(b) = json_body {
        req = req.json(&b);
    }
    Ok(req.send()?.error_for_status()?.json()?)
}

fn urlenc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}


pub fn search(service: &str, token: &str, query: &str) -> Result<Vec<Hit>> {
    if token.trim().is_empty() {
        return Err(anyhow!("no token configured"));
    }
    match service {
        ANILIST => {
            let d = anilist(
                token,
                "query($q: String) { Page(perPage: 20) { media(search: $q, type: MANGA) { id title { romaji english native } coverImage { large } chapters } } }",
                json!({ "q": query }),
            )?;
            Ok(d["Page"]["media"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|m| Hit {
                    id: jstr(&m["id"]),
                    title: {
                        let t = &m["title"];
                        let s = jstr(&t["english"]);
                        if !s.is_empty() { s } else { let r = jstr(&t["romaji"]); if !r.is_empty() { r } else { jstr(&t["native"]) } }
                    },
                    cover: m["coverImage"]["large"].as_str().filter(|s| !s.is_empty()).map(String::from),
                    chapters: m["chapters"].as_i64().unwrap_or(0),
                })
                .collect())
        }
        MAL => {
            let d = mal(token, reqwest::Method::GET, &format!("/manga?q={}&limit=20", urlenc(query)), None)?;
            Ok(d["data"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|n| {
                    let m = &n["node"];
                    Hit {
                        id: jstr(&m["id"]),
                        title: jstr(&m["title"]),
                        cover: m["main_picture"]["medium"].as_str().filter(|s| !s.is_empty()).map(String::from),
                        chapters: m["num_chapters"].as_i64().unwrap_or(0),
                    }
                })
                .collect())
        }
        KITSU => {
            let d = kitsu(token, reqwest::Method::GET, &format!("/manga?filter[text]={}&page[limit]=20", urlenc(query)), None)?;
            Ok(d["data"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|m| {
                    let a = &m["attributes"];
                    Hit {
                        id: jstr(&m["id"]),
                        title: {
                            let en = jstr(&a["titles"]["en"]);
                            if !en.is_empty() { en } else { let r = jstr(&a["titles"]["en_jp"]); if !r.is_empty() { r } else { jstr(&a["canonicalTitle"]) } }
                        },
                        cover: a["posterImage"]["small"].as_str().filter(|s| !s.is_empty()).map(String::from),
                        chapters: a["chapterCount"].as_i64().unwrap_or(0),
                    }
                })
                .collect())
        }
        other => Err(anyhow!("unknown tracker {other}")),
    }
}

pub fn read_progress(service: &str, token: &str, remote_id: &str) -> Result<Progress> {
    match service {
        ANILIST => {
            let id: i64 = remote_id.parse().map_err(|_| anyhow!("bad id"))?;
            match anilist(token, "query($id: Int!) { MediaList(mediaId: $id) { progress score status } }", json!({ "id": id })) {
                Ok(v) if v["MediaList"].is_object() => Ok(Progress {
                    chapters_read: v["MediaList"]["progress"].as_i64().unwrap_or(0),
                    score: v["MediaList"]["score"].as_i64().unwrap_or(0),
                    status: jstr(&v["MediaList"]["status"]),
                    remote_title: String::new(),
                }),
                _ => Ok(Progress::default()),
            }
        }
        MAL => {
            let d = mal(token, reqwest::Method::GET, &format!("/manga/{remote_id}?fields=num_chapters,my_list_status"), None)?;
            Ok(Progress {
                chapters_read: d["my_list_status"]["num_chapters_read"].as_i64().unwrap_or(0),
                score: d["my_list_status"]["score"].as_i64().unwrap_or(0),
                status: jstr(&d["my_list_status"]["status"]),
                remote_title: jstr(&d["title"]),
            })
        }
        KITSU => {
            // Search stores the *manga* id; progress lives on a library entry.
            // Resolve (user, manga) -> entry id, defaulting to "not on list yet".
            let me = kitsu(token, reqwest::Method::GET, "/users", None)?;
            let uid = jstr(&me["data"][0]["id"]);
            if uid.is_empty() { return Ok(Progress::default()); }
            let d = kitsu(token, reqwest::Method::GET, &format!("/library-entries?filter[user_id]={uid}&filter[media_id]={remote_id}&page[limit]=1"), None)?;
            match d["data"].as_array().and_then(|a| a.first()) {
                Some(e) => {
                    let a = &e["attributes"];
                    Ok(Progress {
                        chapters_read: a["progress"].as_i64().unwrap_or(0),
                        score: a["score"].as_i64().unwrap_or(0),
                        status: jstr(&a["status"]),
                        remote_title: String::new(),
                    })
                }
                None => Ok(Progress::default()),
            }
        }
        other => Err(anyhow!("unknown tracker {other}")),
    }
}

/// Writes read progress to the tracker. The caller must never send a lower number
/// than the tracker already has (it compares first); status "" = keep/reading.
pub fn push_progress(service: &str, token: &str, remote_id: &str, chapters_read: i64, status: &str) -> Result<()> {
    match service {
        ANILIST => {
            let st = if status.is_empty() { "CURRENT" } else { status };
            anilist(
                token,
                "mutation($mid: Int!, $prog: Int, $status: MediaListStatus) { SaveMediaListEntry(mediaId: $mid, progress: $prog, status: $status) { progress status } }",
                json!({ "mid": remote_id.parse::<i64>().map_err(|_| anyhow!("bad id"))?, "prog": chapters_read, "status": st }),
            )?;
            Ok(())
        }
        MAL => {
            let body = json!({ "num_chapters_read": chapters_read, "status": status });
            mal(token, reqwest::Method::PUT, &format!("/manga/{remote_id}/my_list_status"), Some(body))?;
            Ok(())
        }
        KITSU => {
            // remote_id is the manga id (what search stores). Find or create the
            // user's library entry for it, then set progress on that entry.
            let me = kitsu(token, reqwest::Method::GET, "/users", None)?;
            let uid = jstr(&me["data"][0]["id"]);
            if uid.is_empty() { return Err(anyhow!("Kitsu: could not resolve user")); }
            let existing = kitsu(token, reqwest::Method::GET, &format!("/library-entries?filter[user_id]={uid}&filter[media_id]={remote_id}&page[limit]=1"), None)?;
            let attrs = json!({ "progress": chapters_read, "status": if status.is_empty() { "current" } else { status } });
            match existing["data"].as_array().and_then(|a| a.first()).map(|e| jstr(&e["id"])) {
                Some(entry_id) if !entry_id.is_empty() => {
                    let body = json!({ "data": { "type": "libraryEntries", "id": entry_id, "attributes": attrs } });
                    kitsu(token, reqwest::Method::PATCH, &format!("/library-entries/{entry_id}"), Some(body))?;
                }
                _ => {
                    let body = json!({ "data": { "type": "libraryEntries", "attributes": attrs,
                        "relationships": { "user": { "data": { "type": "users", "id": uid } }, "media": { "data": { "type": "manga", "id": remote_id } } } } });
                    kitsu(token, reqwest::Method::POST, "/library-entries", Some(body))?;
                }
            }
            Ok(())
        }
        other => Err(anyhow!("unknown tracker {other}")),
    }
}

/// Who am I? Used to validate a freshly pasted token.
pub fn whoami(service: &str, token: &str) -> Result<String> {
    match service {
        ANILIST => {
            let d = anilist(token, "{ Viewer { name } }", json!({}))?;
            Ok(jstr(&d["Viewer"]["name"]))
        }
        MAL => {
            let d = mal(token, reqwest::Method::GET, "/users/@me", None)?;
            Ok(jstr(&d["name"]))
        }
        KITSU => {
            let d = kitsu(token, reqwest::Method::GET, "/users", None)?;
            Ok(jstr(&d["data"][0]["attributes"]["name"]))
        }
        other => Err(anyhow!("unknown tracker {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn urlenc_escapes() {
        assert_eq!(urlenc("a b&c"), "a%20b%26c");
        assert_eq!(urlenc("Frieren: Beyond"), "Frieren%3A%20Beyond");
    }
    #[test]
    fn no_token_is_an_error() {
        assert!(search(ANILIST, "", "x").is_err());
    }
}
