//! Live TV: M3U/M3U8 playlist import + channel store + playback.
//!
//! Playlists are user-supplied (URL or local file — e.g. the public
//! iptv-org lists); the parsed channels are kept in `livetv.json` next to
//! the library DB. Playback reuses the mpv player in its own window (no
//! library series involved), so no extra downloads beyond the optional
//! player install anime playback already uses.
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::State;

use crate::commands::{run_blocking, CmdResult};
use crate::state::AppState as S;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Channel {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub logo: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    /// Playlist source id this channel came from (its URL, or `file:<path>`).
    #[serde(default)]
    pub source: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlaylistSource {
    pub id: String,
    /// "url" or "file".
    pub kind: String,
    /// The URL or filesystem path the playlist came from.
    pub location: String,
    pub name: String,
    #[serde(default)]
    pub count: usize,
}

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    sources: Vec<PlaylistSource>,
    #[serde(default)]
    channels: Vec<Channel>,
}

fn store_path() -> PathBuf {
    crate::db::data_dir().join("livetv.json")
}

fn load_store() -> Store {
    std::fs::read_to_string(store_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_store(store: &Store) -> Result<()> {
    let path = store_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string(store)?)
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("saving {}", path.display()))?;
    Ok(())
}

fn attr<'a>(line: &'a str, key: &str) -> Option<String> {
    let pat = format!("{key}=\"");
    let i = line.find(&pat)? + pat.len();
    let rest = &line[i..];
    let j = rest.find('"')?;
    Some(rest[..j].to_string())
}

/// `#EXTINF:-1 attr="v",Channel Name` -> the name after the first comma
/// outside quotes.
fn extinf_name(line: &str) -> String {
    let mut in_q = false;
    for (idx, c) in line.char_indices() {
        match c {
            '"' => in_q = !in_q,
            ',' if !in_q => return line[idx + 1..].trim().to_string(),
            _ => {}
        }
    }
    line.trim().trim_start_matches('#').trim().to_string()
}

/// Parses M3U/M3U8 text into (name, logo, group, url) rows. Lines that are
/// not part of an #EXTINF entry (blank, other directives like #EXTVLCOPT)
/// are skipped; the stream URL is the next non-# line after each #EXTINF.
pub fn parse_m3u(text: &str) -> Vec<Channel> {
    let mut out: Vec<Channel> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut pending: Option<(String, Option<String>, Option<String>)> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("#EXTINF") {
            pending = Some((extinf_name(line), attr(line, "tvg-logo"), attr(line, "group-title")));
        } else if line.starts_with('#') || line.is_empty() {
            continue;
        } else if let Some((name, logo, group)) = pending.take() {
            if seen.insert(line.to_string()) {
                out.push(Channel {
                    name: if name.is_empty() { line.to_string() } else { name },
                    url: line.to_string(),
                    logo,
                    group,
                    source: String::new(),
                });
            }
        }
    }
    out
}

fn source_display_name(location: &str, provided: Option<&str>) -> String {
    if let Some(n) = provided.map(str::trim).filter(|s| !s.is_empty()) {
        return n.to_string();
    }
    let base = location
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(location)
        .split('?')
        .next()
        .unwrap_or(location);
    let stem = base
        .strip_suffix(".m3u8")
        .or_else(|| base.strip_suffix(".m3u"))
        .unwrap_or(base);
    if stem.is_empty() {
        location.to_string()
    } else {
        stem.to_string()
    }
}

/// Replaces one source's channels with a fresh parse and upserts its
/// PlaylistSource row. Returns the channel count.
fn apply_import(store: &mut Store, source: PlaylistSource, mut channels: Vec<Channel>) -> usize {
    let id = source.id.clone();
    for c in &mut channels {
        c.source = id.clone();
    }
    let count = channels.len();
    store.channels.retain(|c| c.source != id);
    store.channels.extend(channels);
    store.sources.retain(|s| s.id != id);
    store.sources.push(PlaylistSource { count, ..source });
    count
}

fn fetch_playlist_text(url: &str) -> Result<String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("TachiPi/0.1 (+desktop reader)")
        .timeout(std::time::Duration::from_secs(120))
        .build()?;
    let text = client
        .get(url)
        .send()?
        .error_for_status()?
        .text()?;
    Ok(text)
}

fn import_url_blocking(url: &str, name: Option<String>) -> Result<usize> {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(anyhow!("playlist URL must start with http:// or https://"));
    }
    let text = fetch_playlist_text(url)?;
    let channels = parse_m3u(&text);
    if channels.is_empty() {
        return Err(anyhow!("no channels found in that playlist"));
    }
    let display = source_display_name(url, name.as_deref());
    let mut store = load_store();
    let n = apply_import(
        &mut store,
        PlaylistSource {
            id: url.to_string(),
            kind: "url".to_string(),
            location: url.to_string(),
            name: display,
            count: 0,
        },
        channels,
    );
    save_store(&store)?;
    Ok(n)
}

fn import_file_blocking(path: &str) -> Result<usize> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {path}"))?;
    let text = String::from_utf8_lossy(&bytes);
    let channels = parse_m3u(&text);
    if channels.is_empty() {
        return Err(anyhow!("no channels found in that playlist"));
    }
    let display = source_display_name(path, None);
    let id = format!("file:{path}");
    let mut store = load_store();
    let n = apply_import(
        &mut store,
        PlaylistSource {
            id,
            kind: "file".to_string(),
            location: path.to_string(),
            name: display,
            count: 0,
        },
        channels,
    );
    save_store(&store)?;
    Ok(n)
}

#[tauri::command]
pub async fn livetv_list() -> CmdResult<serde_json::Value> {
    run_blocking(move || {
        let store = load_store();
        Ok(serde_json::json!({
            "sources": store.sources,
            "channels": store.channels,
        }))
    })
    .await
}

#[tauri::command]
pub async fn livetv_import_url(url: String, name: Option<String>) -> CmdResult<usize> {
    run_blocking(move || import_url_blocking(&url, name)).await
}

#[tauri::command]
pub async fn livetv_import_file(path: String) -> CmdResult<usize> {
    run_blocking(move || import_file_blocking(&path)).await
}

#[tauri::command]
pub async fn livetv_remove_source(id: String) -> CmdResult<()> {
    run_blocking(move || {
        let mut store = load_store();
        store.sources.retain(|s| s.id != id);
        store.channels.retain(|c| c.source != id);
        save_store(&store)?;
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn livetv_refresh() -> CmdResult<String> {
    run_blocking(move || {
        let store = load_store();
        let urls: Vec<(String, String)> = store
            .sources
            .iter()
            .filter(|s| s.kind == "url")
            .map(|s| (s.id.clone(), s.location.clone()))
            .collect();
        let mut ok = 0usize;
        let mut failed = 0usize;
        for (id, loc) in &urls {
            match fetch_playlist_text(loc).map(|t| parse_m3u(&t)) {
                Ok(channels) if !channels.is_empty() => {
                    let mut st = load_store();
                    if let Some(src) = st.sources.iter().find(|s| &s.id == id).cloned() {
                        apply_import(&mut st, src, channels);
                        let _ = save_store(&st);
                    }
                    ok += 1;
                }
                _ => failed += 1,
            }
        }
        Ok(if failed == 0 {
            format!("Refreshed {ok} playlist{}", if ok == 1 { "" } else { "s" })
        } else {
            format!("Refreshed {ok} of {} playlists ({failed} failed — offline or unreachable)", ok + failed)
        })
    })
    .await
}

/// Plays a live stream URL in the mpv player (its own window). Live TV
/// channels have no library series behind them, so this bypasses the
/// episode resolver entirely.
#[tauri::command]
pub async fn play_stream_url(state: State<'_, Arc<S>>, url: String, title: String) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        let u = url.trim();
        if !(u.starts_with("http://")
            || u.starts_with("https://")
            || u.starts_with("rtmp://")
            || u.starts_with("rtsp://"))
        {
            anyhow::bail!("unsupported stream URL");
        }
        if !st.player.installed() {
            st.player.install();
            anyhow::bail!("the player is still downloading — try playing again in a moment");
        }
        let _ = title;
        st.player.open(u, &[], &[], &[], &[], 0.0, None, None)?;
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_extinf_entries() {
        let text = "#EXTM3U x-tvg-url=\"https://epg.example/guide.xml\"\r\n\
#EXTINF:-1 tvg-id=\"24News.in@SD\" tvg-logo=\"https://img.example/24.png\" group-title=\"News\",24 News (576p)\r\n\
https://example.com/24/index.m3u8\r\n\
#EXTVLCOPT:http-user-agent=Mozilla/5.0\r\n\
#EXTINF:-1 group-title=\"Malayalam\",Manorama News\r\n\
https://example.com/manorama/index.m3u8\r\n\
#EXTINF:-1,Plain Name\r\n\
https://example.com/plain.m3u8\r\n";
        let chans = parse_m3u(text);
        assert_eq!(chans.len(), 3);
        assert_eq!(chans[0].name, "24 News (576p)");
        assert_eq!(chans[0].logo.as_deref(), Some("https://img.example/24.png"));
        assert_eq!(chans[0].group.as_deref(), Some("News"));
        assert_eq!(chans[0].url, "https://example.com/24/index.m3u8");
        assert_eq!(chans[1].name, "Manorama News");
        assert_eq!(chans[1].group.as_deref(), Some("Malayalam"));
        assert_eq!(chans[2].name, "Plain Name");
    }

    #[test]
    fn apply_import_replaces_source_channels() {
        let mut store = Store::default();
        let src = |id: &str| PlaylistSource {
            id: id.to_string(),
            kind: "url".to_string(),
            location: id.to_string(),
            name: id.to_string(),
            count: 0,
        };
        let one = |name: &str| Channel {
            name: name.to_string(),
            url: format!("https://x/{name}"),
            logo: None,
            group: None,
            source: String::new(),
        };
        assert_eq!(apply_import(&mut store, src("a"), vec![one("1"), one("2")]), 2);
        assert_eq!(apply_import(&mut store, src("a"), vec![one("3")]), 1);
        assert_eq!(store.channels.len(), 1);
        assert_eq!(store.channels[0].name, "3");
        assert_eq!(store.channels[0].source, "a");
        assert_eq!(store.sources.len(), 1);
        assert_eq!(store.sources[0].count, 1);
    }
}
