//! Client for a Suwayomi-Server anime host (Aniyomi `AnimeSource` APKs).
//!
//! Upstream Suwayomi-Server is manga-only today: its GraphQL has no
//! Anime/Episode/Hoster/Video types and its AndroidCompat loader only
//! instantiates `CatalogueSource`, so real Aniyomi APKs cannot run yet
//! (see `anime.md` §5.3/P7). This client targets the anime GraphQL surface
//! the fork/upstream needs to add — `fetchSourceAnime`,
//! `fetchAnimeAndEpisodes`, `fetchEpisodeHosters`, `fetchHosterVideos` —
//! mirroring `suwayomi.rs` so it works unchanged once such a host exists.
//! Until then every call fails with a clear "no anime host" error instead
//! of a raw GraphQL type error.

use super::{jstr, ChapterEntry, HosterEntry, Listing, MangaEntry, Source, TrackEntry, TsEntry, VideoEntry};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};

/// `genre` arrives as a JSON string list in the planned fork schema, but
/// tolerate a single `", "`-joined string (the raw `SAnime.genre` shape) so a
/// host that serializes the model field verbatim still parses.
fn parse_genres(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().map(jstr).filter(|s| !s.trim().is_empty()).collect(),
        Value::String(s) => s.split(", ").map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).collect(),
        _ => vec![],
    }
}

/// Append flat server arg pairs to `into`, filtering malformed leftovers.
/// The client schema is `[k, v, k, v, …]`; `ffmpegVideoArgs` is download-only
/// and must never be merged into stream args by accident (see `parse_video`).
fn push_flat_args(into: &mut Vec<(String, String)>, v: &Value) {
    match v {
        Value::Array(a) => {
            let mut it = a.iter();
            while let (Some(k), Some(val)) = (it.next(), it.next()) {
                into.push((jstr(k), jstr(val)));
            }
        }
        Value::Object(o) => {
            for (k, val) in o {
                into.push((k.clone(), jstr(val)));
            }
        }
        _ => {}
    }
}

fn parse_flat_args(v: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    push_flat_args(&mut out, v);
    out
}

pub struct Aniyomi {
    pub base: String,
    pub sid: String,
}

/// WebView site-field probe cache (module-level so `list_server_sources`
/// can pass a `&'static` cache to the shared suwayomi helper).
static ANIME_SITE_FIELD: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

const ANIME_FIELDS: &str = "id title thumbnailUrl backgroundUrl description author artist genre status seasonNumber";
const EPISODE_FIELDS: &str = "id name episodeNumber filler scanlator uploadDate previewUrl";
const VIDEO_FIELDS: &str = "videoUrl videoTitle resolution bitrate preferred headers subtitleTracks { url lang } audioTracks { url lang } timestamps { start end name type } mpvArgs ffmpegStreamArgs ffmpegVideoArgs";
/// Hoster selection fields plus the nested eager `videoList` (legacy
/// `no_hoster_list` hosters arrive with videos pre-populated; lazy hosters
/// return `videoList: null` and are resolved via `fetchHosterVideos`).
const HOSTER_FIELDS: &str = "hosterUrl hosterName internalData lazy videoList { videoUrl videoTitle resolution bitrate preferred headers subtitleTracks { url lang } audioTracks { url lang } timestamps { start end name type } mpvArgs ffmpegStreamArgs ffmpegVideoArgs }";

/// `SAnime.status` int → display string (Aniyomi model order).
pub fn anime_status(n: i64) -> &'static str {
    match n {
        1 => "Ongoing",
        2 => "Completed",
        3 => "Licensed",
        4 => "Publishing finished",
        5 => "Cancelled",
        6 => "On hiatus",
        7 => "Upcoming",
        _ => "",
    }
}

fn parse_headers(v: &Value) -> Vec<(String, String)> {
    // Headers arrive as a list of "Key: value" strings (OkHttp Headers joined).
    match v {
        Value::Array(a) => a
            .iter()
            .filter_map(|h| jstr(h).split_once(':').map(|(k, val)| (k.trim().to_string(), val.trim().to_string())))
            .collect(),
        Value::Object(o) => o.iter().map(|(k, val)| (k.clone(), jstr(val))).collect(),
        _ => vec![],
    }
}

fn parse_args(v: &Value) -> Vec<(String, String)> {
    // mpvArgs/ffmpeg args arrive as flat [k, v, k, v, …] lists or {k: v} maps.
    parse_flat_args(v)
}

fn parse_timestamp_seconds(v: &Value) -> i64 {
    // GraphQL `Double` timestamps arrive as JSON floats (90.0); tolerate ints.
    v.as_f64().map(|n| n.round() as i64).unwrap_or(0)
}

fn parse_tracks(v: &Value) -> Vec<TrackEntry> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|t| TrackEntry { url: jstr(&t["url"]), lang: jstr(&t["lang"]), title: jstr(&t["title"]) })
        .collect()
}

pub fn parse_video(v: &Value) -> VideoEntry {
    // `ffmpegStreamArgs` tweak how the stream is *read*; `ffmpegVideoArgs`
    // are download-output args. The shared `VideoEntry.ffmpeg_args` lane is
    // used for downloads (allowlist-filtered at use), so append video args
    // after stream args in that order. Playback never consumes ffmpeg args.
    let mut ffmpeg_args = parse_args(&v["ffmpegStreamArgs"]);
    push_flat_args(&mut ffmpeg_args, &v["ffmpegVideoArgs"]);
    VideoEntry {
        url: jstr(&v["videoUrl"]),
        title: jstr(&v["videoTitle"]),
        resolution: v["resolution"].as_i64().unwrap_or(0),
        headers: parse_headers(&v["headers"]),
        preferred: v["preferred"].as_bool().unwrap_or(false),
        subtitle_tracks: parse_tracks(&v["subtitleTracks"]),
        audio_tracks: parse_tracks(&v["audioTracks"]),
        timestamps: v["timestamps"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| TsEntry { start: parse_timestamp_seconds(&t["start"]), end: parse_timestamp_seconds(&t["end"]), name: jstr(&t["name"]), kind: jstr(&t["type"]) })
            .collect(),
        mpv_args: parse_args(&v["mpvArgs"]),
        ffmpeg_args,
    }
}

pub fn parse_hoster(v: &Value) -> HosterEntry {
    let videos = if v["videoList"].is_array() {
        Some(v["videoList"].as_array().into_iter().flatten().map(parse_video).collect())
    } else {
        None
    };
    HosterEntry {
        url: jstr(&v["hosterUrl"]),
        name: jstr(&v["hosterName"]),
        internal_data: jstr(&v["internalData"]),
        lazy: v["lazy"].as_bool().unwrap_or(false),
        videos,
    }
}

pub fn parse_anime(base: &str, a: &Value) -> MangaEntry {
    let status = a["status"].as_i64().map(anime_status).unwrap_or("");
    let cover = a["thumbnailUrl"].as_str().filter(|s| !s.is_empty()).map(|u| super::suwayomi::abs_url(base, u));
    // Related anime: extensions embed a "Related series:" section in the
    // synopsis (same convention the manga parser understands). The anime
    // model also has getRelatedAnimeList, but the fork GraphQL exposes no
    // related field yet — parse the description like manga does, and also
    // accept explicit `related`/`relatedAnime` fields when a fork adds them.
    let description = jstr(&a["description"]);
    let mut related = crate::logic::related_from_description(&description);
    let explicit = a["related"].as_array().into_iter().flatten().chain(a["relatedAnime"].as_array().into_iter().flatten());
    for r in explicit {
        let name = if r.is_string() {
            jstr(r)
        } else {
            let t = jstr(&r["title"]);
            if t.is_empty() { jstr(&r["name"]) } else { t }
        };
        if !name.is_empty() && !related.iter().any(|x| x.eq_ignore_ascii_case(&name)) {
            related.push(name);
        }
    }
    MangaEntry {
        key: jstr(&a["id"]),
        title: jstr(&a["title"]),
        cover,
        description,
        author: jstr(&a["author"]),
        artist: jstr(&a["artist"]),
        genres: parse_genres(&a["genre"]),
        status: status.to_string(),
        related,
        season_number: a["seasonNumber"].as_f64().unwrap_or(-1.0),
    }
}

impl Aniyomi {
    pub fn new(base: &str, sid: &str) -> Self {
        Self { base: super::suwayomi::norm(base), sid: sid.to_string() }
    }

    /// Does this server answer the anime GraphQL at all? Upstream
    /// Suwayomi-Server is manga-only (its SourceMutation only knows
    /// fetchSourceManga/fetchMangaAndChapters), so the probe errors with an
    /// "Unknown type 'FetchSourceAnimeType'"-style validation message. Any
    /// *other* failure (server down, timeout) also means "no host answers
    /// anime calls right now" — callers use this to keep dead `anime:`
    /// sources out of Browse instead of surfacing that raw error per click.
    pub fn host_available(base: &str) -> bool {
        // Short-TTL cache: this is a full GraphQL query used as a boolean
        // probe from many paths (sources load, engine status, installs).
        // Positives cache 30s, negatives 5s (a starting server shouldn't
        // be hidden for long).
        use std::sync::{Mutex, OnceLock};
        use std::time::{Duration, Instant};
        static CACHE: OnceLock<Mutex<std::collections::HashMap<String, (Instant, bool)>>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
        if let Ok(map) = cache.lock() {
            if let Some((at, v)) = map.get(base) {
                let ttl = if *v { Duration::from_secs(30) } else { Duration::from_secs(5) };
                if at.elapsed() < ttl {
                    return *v;
                }
            }
        }
        let v = Self::list_server_sources(base).is_ok();
        if let Ok(mut map) = cache.lock() {
            map.insert(base.to_string(), (Instant::now(), v));
        }
        v
    }

    /// Only GraphQL *validation* failures (the field/type doesn't exist on
    /// this server — i.e. upstream manga-only Suwayomi) mean "no anime host".
    /// Execution errors from a healthy fork ("Anime source … not found",
    /// extension crashes, …) must pass through verbatim: the previous
    /// version rewrote every `fetchSourceAnime` error into the no-host
    /// message, which misdiagnosed an unmigrated install as "upstream".
    fn err_no_host(e: anyhow::Error) -> anyhow::Error {
        let msg = e.to_string();
        let validation_only = msg.contains("Cannot query field")
            || msg.contains("Unknown type")
            || msg.contains("Validation error");
        if validation_only {
            anyhow!("this Suwayomi server has no anime host yet (upstream is manga-only) — anime APK extensions need a server with AnimeSource support. ({msg})")
        } else {
            e
        }
    }

    fn list(&self, kind: &str, page: u32, query: Option<&str>) -> Result<Listing> {
        let d = super::suwayomi::gql(
            &self.base,
            &format!("mutation($s: LongString!, $t: FetchSourceAnimeType!, $p: Int!, $q: String) {{ fetchSourceAnime(input: {{ source: $s, type: $t, page: $p, query: $q }}) {{ hasNextPage animes {{ {ANIME_FIELDS} }} }} }}"),
            json!({ "s": self.sid, "t": kind, "p": page.max(1), "q": query }),
        )
        .map_err(Self::err_no_host)?;
        let r = &d["fetchSourceAnime"];
        Ok((
            r["animes"].as_array().into_iter().flatten().map(|a| parse_anime(&self.base, a)).collect(),
            r["hasNextPage"].as_bool().unwrap_or(false),
        ))
    }

    /// Numeric server id for an anime/episode key. Legacy rows from the old
    /// Jellyfin build store URL keys (`/watch/one-piece-odmau#1642`) — those
    /// are NOT numeric, and failing here with a raw "bad id …" hid the real
    /// problem (Todo.md: refreshing such a series showed `bad id …`).
    /// Surface the clear no-host/legacy explanation instead; the host check
    /// would fail anyway since upstream Suwayomi has no anime GraphQL.
    fn id(key: &str) -> Result<i64> {
        key.trim().parse::<i64>().map_err(|_| {
            anyhow!(
                "this anime entry can't load episodes yet: it was saved by an older build with a non-numeric key ({key}), and this Suwayomi server has no anime host (upstream is manga-only) — anime APK extensions need a server with AnimeSource support"
            )
        })
    }

    /// Anime sources a server with an anime host reports. Errors (upstream
    /// Suwayomi has no such query) just yield an empty list via the caller.
    pub fn list_server_sources(base: &str) -> Result<Vec<super::SourceInfo>> {
        // The site field must belong to the anime node type itself. The
        // previous `SourceType` fallback probed the MANGA node type,
        // found its `homeUrl`, and selected it on `AnimeSourceType` —
        // which has no such field on the fork (it has no site field at
        // all) — so this query failed GraphQL validation on every load,
        // `anime_host` stayed false, and every installed anime source
        // was flagged `needs_server` (the false "running server predates
        // anime support" banner) while the fork answered `animeSources`
        // fine without the field.
        let site_field = super::suwayomi::source_site_field(base, "AnimeSourceType", &ANIME_SITE_FIELD);
        let query = |sel: &str| format!("{{ animeSources {{ nodes {{ id name lang supportsLatest contentWarning pkgName{sel} }} }} }}");
        let sel = site_field.as_deref().map(|f| format!(" {f}")).unwrap_or_default();
        let d = match super::suwayomi::gql(base, &query(&sel), json!({})) {
            Ok(d) => d,
            // A probed field the node type rejects must not lose the
            // whole list: retry without any site selection.
            Err(_) if site_field.is_some() => super::suwayomi::gql(base, &query(""), json!({}))?,
            Err(e) => return Err(e),
        };
        Ok(d["animeSources"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| {
                let lang = jstr(&s["lang"]);
                let site_url = site_field.as_deref().map(|f| jstr(&s[f])).unwrap_or_default();
                super::SourceInfo {
                    id: format!("anime:{}", jstr(&s["id"])),
                    name: jstr(&s["name"]),
                    lang: if lang == "localsourcelang" { "local".into() } else { lang },
                    latest: s["supportsLatest"].as_bool().unwrap_or(false),
                    nsfw: s["contentWarning"] == "NSFW",
                    ext_pkg: jstr(&s["pkgName"]),
                    needs_server: false,
                    site_url,
                }
            })
            .collect())
    }
}


impl Source for Aniyomi {
    fn popular(&self, page: u32) -> Result<Listing> {
        self.list("POPULAR", page, None)
    }
    fn latest(&self, page: u32) -> Result<Listing> {
        self.list("LATEST", page, None)
    }
    fn search(&self, q: &str, page: u32) -> Result<Listing> {
        self.list("SEARCH", page, Some(q))
    }
    fn details(&self, key: &str) -> Result<MangaEntry> {
        let id = Self::id(key)?;
        let d = super::suwayomi::gql(
            &self.base,
            &format!("mutation($id: Int!) {{ fetchAnimeAndEpisodes(input: {{ id: $id, fetchAnime: true, fetchEpisodes: false }}) {{ anime {{ {ANIME_FIELDS} }} }} }}"),
            json!({ "id": id }),
        )
        .map_err(Self::err_no_host);
        match d {
            Ok(d) => Ok(parse_anime(&self.base, &d["fetchAnimeAndEpisodes"]["anime"])),
            Err(e) => {
                // Some extensions crash while materializing the *episode*
                // list even when only the anime itself was asked for
                // ("lateinit property url has not been initialized" from
                // /fetchAnimeAndEpisodes — the fork builds both payloads).
                // Retry with episodes explicitly off in case the host
                // honors that; if it still fails, surface the friendly
                // message (gql already mapped it when recognizable).
                let d2 = super::suwayomi::gql(
                    &self.base,
                    &format!("mutation($id: Int!) {{ fetchAnimeAndEpisodes(input: {{ id: $id, fetchAnime: true, fetchEpisodes: false }}) {{ anime {{ {ANIME_FIELDS} }} }} }}"),
                    json!({ "id": id }),
                );
                match d2 {
                    Ok(d2) => Ok(parse_anime(&self.base, &d2["fetchAnimeAndEpisodes"]["anime"])),
                    Err(_) => Err(e),
                }
            }
        }
    }
    fn resolve_by_title(&self, title: &str) -> Result<Option<MangaEntry>> {
        let (items, _) = self.list("SEARCH", 1, Some(title))?;
        let want = crate::downloads::valid_filename(title.trim()).to_lowercase();
        for e in items {
            if crate::downloads::valid_filename(&e.title).to_lowercase() == want {
                return Ok(Some(e));
            }
        }
        Ok(None)
    }
    fn chapters(&self, key: &str) -> Result<Vec<ChapterEntry>> {
        let d = super::suwayomi::gql(
            &self.base,
            &format!("mutation($id: Int!) {{ fetchAnimeAndEpisodes(input: {{ id: $id, fetchAnime: false, fetchEpisodes: true }}) {{ episodes {{ {EPISODE_FIELDS} sourceOrder }} }} }}"),
            json!({ "id": Self::id(key)? }),
        )
        .map_err(Self::err_no_host)?;
        let mut out: Vec<(i64, ChapterEntry)> = d["fetchAnimeAndEpisodes"]["episodes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| {
                (
                    e["sourceOrder"].as_i64().unwrap_or(0),
                    ChapterEntry {
                        key: jstr(&e["id"]),
                        name: jstr(&e["name"]),
                        number: e["episodeNumber"].as_f64().unwrap_or(-1.0),
                        scanlator: jstr(&e["scanlator"]),
                        date: e["uploadDate"].as_i64().unwrap_or(0) / 1000,
                        page: String::new(),
                        filler: e["filler"].as_bool().unwrap_or(false),
                        preview_url: jstr(&e["previewUrl"]),
                    },
                )
            })
            // Drop episodes the extension returned without an id/name:
            // they are the server-side cousins of the "lateinit property
            // url" crash (placeholder rows with no playable target) and
            // would only render as broken, unopenable rows.
            .filter(|(_, c)| !c.key.trim().is_empty() && !c.name.trim().is_empty())
            .collect();
        // Canonical order = newest-first. `sourceOrder` is NOT reliable for
        // anime: some extensions report it ascending by air date, others
        // descending by list position, and at least one widely used source
        // inverts it — sorting by it reversed the whole episode list
        // (Todo.md: "order of the anime episodes is reversed, throwing
        // sorting by asc/desc and next/previous out of whack"). Episode
        // NUMBER is the ground truth users navigate by, so sort by that
        // (descending); fall back to sourceOrder only for unnumbered rows.
        out.sort_by(|a, b| {
            let (an, bn) = (a.1.number, b.1.number);
            if an >= 0.0 && bn >= 0.0 && an != bn {
                return bn.partial_cmp(&an).unwrap_or(std::cmp::Ordering::Equal);
            }
            b.0.cmp(&a.0)
        });
        Ok(out.into_iter().map(|x| x.1).collect())
    }
    fn pages(&self, _manga_key: &str, _chapter_key: &str) -> Result<Vec<String>> {
        Err(anyhow!("video source — use hosters/videos"))
    }
    fn is_video(&self) -> bool {
        true
    }
    fn hosters(&self, _manga_key: &str, chapter_key: &str) -> Result<Vec<HosterEntry>> {
        let d = super::suwayomi::gql(
            &self.base,
            &format!("mutation($e: Int!) {{ fetchEpisodeHosters(input: {{ episodeId: $e }}) {{ hosters {{ {HOSTER_FIELDS} }} }} }}"),
            json!({ "e": Self::id(chapter_key)? }),
        )
        .map_err(Self::err_no_host)?;
        Ok(d["fetchEpisodeHosters"]["hosters"].as_array().into_iter().flatten().map(parse_hoster).collect())
    }
    fn videos(&self, hoster: &HosterEntry) -> Result<Vec<VideoEntry>> {
        if let Some(v) = &hoster.videos {
            return Ok(v.clone());
        }
        let d = super::suwayomi::gql(
            &self.base,
            &format!("mutation($s: LongString!, $u: String!, $d: String!) {{ fetchHosterVideos(input: {{ source: $s, hosterUrl: $u, internalData: $d }}) {{ videos {{ {VIDEO_FIELDS} }} }} }}"),
            json!({ "s": self.sid, "u": hoster.url, "d": hoster.internal_data }),
        )
        .map_err(Self::err_no_host)?;
        Ok(d["fetchHosterVideos"]["videos"].as_array().into_iter().flatten().map(parse_video).collect())
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anime_status_ints() {
        assert_eq!(anime_status(1), "Ongoing");
        assert_eq!(anime_status(2), "Completed");
        assert_eq!(anime_status(99), "");
    }

    #[test]
    fn canned_hoster_video_mapping() {
        let h = serde_json::json!({
            "hosterUrl": "https://embed.example/e/1",
            "hosterName": "VidCloud",
            "internalData": "opaque-123",
            "lazy": true
        });
        let hoster = parse_hoster(&h);
        assert_eq!(hoster.name, "VidCloud");
        assert_eq!(hoster.internal_data, "opaque-123");
        assert!(hoster.lazy);
        assert!(hoster.videos.is_none());

        let v = serde_json::json!({
            "videoUrl": "https://cdn.example/1080.m3u8",
            "videoTitle": "1080p",
            "resolution": 1080,
            "preferred": true,
            "headers": ["Referer: https://embed.example/", "User-Agent: TachiPi/0.1"],
            "subtitleTracks": [{"url": "https://cdn.example/en.vtt", "lang": "en"}],
            "audioTracks": [],
            "timestamps": [{"start": 0.0, "end": 90.0, "name": "OP", "type": "Opening"}],
            "mpvArgs": ["hr-seek", "yes", "script", "/tmp/evil.lua"],
            "ffmpegStreamArgs": ["-c:s", "srt"],
            "ffmpegVideoArgs": ["-movflags", "+faststart"]
        });
        let video = parse_video(&v);
        assert_eq!(video.url, "https://cdn.example/1080.m3u8");
        assert_eq!(video.resolution, 1080);
        assert!(video.preferred);
        assert_eq!(video.headers, vec![("Referer".into(), "https://embed.example/".into()), ("User-Agent".into(), "TachiPi/0.1".into())]);
        assert_eq!(video.subtitle_tracks.len(), 1);
        assert_eq!(video.timestamps[0].kind, "Opening");
        assert_eq!((video.timestamps[0].start, video.timestamps[0].end), (0, 90));
        assert_eq!(
            video.ffmpeg_args,
            vec![("-c:s".to_string(), "srt".to_string()), ("-movflags".to_string(), "+faststart".to_string())],
            "stream args first, then download-only video args"
        );
        // Raw args stay raw here (flattened [k, v, k, v] → 2 pairs);
        // filtering happens at play/download time and drops `script`.
        assert_eq!(video.mpv_args.len(), 2);
        assert_eq!(video.mpv_args[0], ("hr-seek".to_string(), "yes".to_string()));
        assert_eq!(crate::source::filter_mpv_args(&video.mpv_args).len(), 1);
    }

    #[test]
    fn no_host_error_is_recognized() {
        // The exact validation error upstream Suwayomi returns for the anime
        // mutations (see Todo.md #1) must map to the readable no-host text.
        let e = anyhow!("Validation error (UnknownType) : Unknown type 'FetchSourceAnimeType'");
        let mapped = Aniyomi::err_no_host(e).to_string();
        assert!(mapped.contains("no anime host yet"), "{mapped}");
        assert!(mapped.contains("FetchSourceAnimeType"), "{mapped}");
        // Unrelated errors (network down etc.) pass through untouched.
        let e2 = anyhow!("connection refused");
        assert_eq!(Aniyomi::err_no_host(e2).to_string(), "connection refused");
        // Execution errors from a healthy fork must NOT be rewritten as
        // "no anime host": the user's exact bug was "Anime source 7055…
        // not found" being mislabeled as upstream-manga-only.
        let e3 = anyhow!("Exception while fetching data (/fetchSourceAnime) : Anime source 7055547649318749672 not found");
        let mapped3 = Aniyomi::err_no_host(e3).to_string();
        assert!(!mapped3.contains("no anime host yet"), "{mapped3}");
        assert!(mapped3.contains("not found"), "{mapped3}");
    }

    #[test]
    fn legacy_url_key_gets_clear_error_not_bad_id() {
        // Todo.md #3: a library row from the old Jellyfin build stores a URL
        // key; refreshing must explain, not die with `bad id …`.
        let e = Aniyomi::id("/watch/one-piece-odmau#1642").unwrap_err().to_string();
        assert!(e.contains("non-numeric key"), "{e}");
        assert!(e.contains("no anime host"), "{e}");
        assert!(e.contains("/watch/one-piece-odmau#1642"), "{e}");
        assert!(!e.starts_with("bad id"), "{e}");
        // Real server ids still parse (incl. surrounding whitespace).
        assert_eq!(Aniyomi::id("4383278740715532790").unwrap(), 4383278740715532790);
        assert_eq!(Aniyomi::id(" 42 ").unwrap(), 42);
    }

    #[test]
    fn eager_no_hoster_list_roundtrips_videos() {
        // Legacy sources return one eager pseudo-hoster whose nested
        // `videoList` must survive `HOSTER_FIELDS` selection + parsing.
        assert!(HOSTER_FIELDS.contains("videoList {"), "hoster query must request nested videoList");
        assert!(HOSTER_FIELDS.contains("ffmpegVideoArgs"), "nested videos must include download args");
        assert!(VIDEO_FIELDS.contains("ffmpegVideoArgs"));
        let h = serde_json::json!({
            "hosterUrl": "",
            "hosterName": "no_hoster_list",
            "internalData": "",
            "lazy": false,
            "videoList": [{
                "videoUrl": "https://cdn.example/ep1.mp4",
                "videoTitle": "Ep 1",
                "resolution": 720,
                "preferred": true,
                "headers": [],
                "subtitleTracks": [],
                "audioTracks": [],
                "timestamps": [],
                "mpvArgs": [],
                "ffmpegStreamArgs": [],
                "ffmpegVideoArgs": []
            }]
        });
        let hoster = parse_hoster(&h);
        assert_eq!(hoster.name, "no_hoster_list");
        assert!(!hoster.lazy);
        let videos = hoster.videos.expect("eager hoster videos");
        assert_eq!(videos.len(), 1);
        assert_eq!(videos[0].url, "https://cdn.example/ep1.mp4");
    }

    #[test]
    fn string_genre_splits_like_model_field() {
        let a = serde_json::json!({
            "id": "7", "title": "Frieren", "thumbnailUrl": "",
            "status": 1, "genre": "Adventure, Drama", "seasonNumber": 1.0
        });
        let e = parse_anime("http://127.0.0.1:4567", &a);
        assert_eq!(e.genres, vec!["Adventure".to_string(), "Drama".to_string()]);
    }

    #[test]
    fn anime_related_from_description_and_fields() {
        // Related embedded in the synopsis (manga convention) must surface —
        // parse_anime used to hard-code `related: vec![]` for anime.
        let a = serde_json::json!({
            "id": "9", "title": "Frieren",
            "description": "An elf mage journeys on.\nRelated series: Sousou no Frieren, Frieren: Beyond Journey's End"
        });
        let e = parse_anime("http://127.0.0.1:4567", &a);
        assert_eq!(e.related, vec!["Sousou no Frieren", "Frieren: Beyond Journey's End"]);
        // Explicit related fields (future fork GraphQL) merge + dedupe.
        let b = serde_json::json!({
            "id": "9", "title": "Frieren", "description": "Sequel bait.\nRelated series: Frieren II",
            "relatedAnime": [{"title": "Frieren II"}, {"name": "Frieren III"}, "Frieren II"]
        });
        let e2 = parse_anime("http://127.0.0.1:4567", &b);
        assert_eq!(e2.related, vec!["Frieren II", "Frieren III"]);
    }

    #[test]
    fn anime_entry_mapping() {
        let a = serde_json::json!({
            "id": "42", "title": "Frieren", "thumbnailUrl": "/api/v1/anime/42/thumbnail",
            "status": 1, "genre": ["Adventure", "Drama"], "seasonNumber": 1.0
        });
        let e = parse_anime("http://127.0.0.1:4567", &a);
        assert_eq!(e.key, "42");
        assert_eq!(e.status, "Ongoing");
        assert_eq!(e.genres, vec!["Adventure".to_string(), "Drama".to_string()]);
        assert_eq!(e.cover.as_deref(), Some("http://127.0.0.1:4567/api/v1/anime/42/thumbnail"));
        assert_eq!(e.season_number, 1.0);
    }
}

