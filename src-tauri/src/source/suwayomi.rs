//! Client for Suwayomi-Server (GraphQL API). Suwayomi hosts real Tachiyomi/Mihon extensions
//! (Android APKs) on a desktop JVM; this is how Browse/Extensions reach them from native Rust.
use super::*;
use anyhow::anyhow;
use serde_json::{json, Value};
use std::sync::OnceLock;

pub struct Suwayomi {
    pub base: String,
    pub sid: String,
}

#[derive(Clone, Debug)]
pub struct ExtInfo {
    pub name: String,
    pub pkg: String,
    pub lang: String,
    pub version: String,
    pub installed: bool,
    pub has_update: bool,
    pub obsolete: bool,
    pub nsfw: bool,
}

#[derive(Clone, Debug)]
pub struct StoreInfo {
    pub name: String,
    pub url: String,
}

pub fn norm(base: &str) -> String {
    base.trim().trim_end_matches('/').to_string()
}

/// Resolve a possibly-relative server URL against the base (shared with the
/// Aniyomi client, whose anime endpoints use the same relative paths).
pub fn abs_url(base: &str, u: &str) -> String {
    if u.starts_with("http") {
        u.to_string()
    } else {
        format!("{}{}", norm(base), u)
    }
}

fn gql_client() -> &'static reqwest::blocking::Client {
    static C: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .user_agent("TachiPi/0.1")
            .timeout(std::time::Duration::from_secs(240)) // sources can be slow
            .build()
            .expect("http client")
    })
}

/// Map a raw JVM/GraphQL server error to a user-readable message. The fork
/// surfaces extension-load failures verbatim ("Exception while fetching
/// data (/updateExtension) : Unsupported anime extension generation 13.0 …",
/// "Bad type on operand stack", "androidx/preference/PreferenceCategory",
/// "No such host is known (anichan.net)") — each is really "this extension /
/// this source site can't run here", which we now say plainly (keeping the
/// host/package detail). Unknown errors pass through untouched.
pub fn friendly_server_error(msg: &str) -> String {
    let low = msg.to_lowercase();
    let clean = |s: &str| s.trim().trim_matches('"').to_string();
    if low.contains("unsupported anime extension generation") {
        let gen = msg.split("generation").nth(1).and_then(|r| r.trim().split_whitespace().next()).unwrap_or("?");
        // Quote the server's own supported set (it says "supports
        // extensions-lib 14 and 16 only" for any rejected generation).
        let supported = msg
            .split("supports extensions-lib")
            .nth(1)
            .map(|r| r.trim().trim_matches('\"').split("only").next().unwrap_or("").trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("14 and 16");
        return format!("This extension targets an unsupported Aniyomi format (generation {gen}) — the extension server supports extensions-lib {supported} only, so it can't be installed. Look for a newer build of this extension in the repository.");
    }
    if low.contains("bad type on operand stack") {
        return "This extension is incompatible with the extension server (its code uses instructions the server's loader rejects). It can't be installed on this server build — try a newer version of the extension, or update the extension server in Settings → Extension server.".into();
    }
    if low.contains("androidx/preference") || low.contains("preferencecategory") {
        return "This extension needs AndroidX Preference classes that the extension server doesn't provide, so it can't be installed here. Try a newer version of the extension, or update the extension server in Settings → Extension server.".into();
    }
    if let Some(host) = msg.split("No such host is known (").nth(1).and_then(|r| r.split(')').next()) {
        return format!("The source's site ({}) couldn't be reached — it may be down or its domain no longer resolves. Try again later, or pick a different source.", clean(host));
    }
    if low.contains("no such host") {
        return "The source's site couldn't be reached (domain not found) — it may be down. Try again later, or pick a different source.".into();
    }
    if low.contains("lateinit") {
        // The extension crashed on an uninitialized `url` field while
        // building its episode/anime list ("lateinit property url has not
        // been initialized" from /fetchAnimeAndEpisodes). The server-side
        // extension is broken for this series — say so plainly instead of
        // surfacing the raw Kotlin/UninitializedPropertyAccessException.
        return "This source couldn't load this anime — one of its episodes has no playable URL yet (the extension returned it without one). Try another episode or a different source.".into();
    }
    msg.to_string()
}

/// Runs a GraphQL query/mutation and returns `data`. GraphQL-level errors become `Err`.
pub fn gql(base: &str, query: &str, vars: Value) -> Result<Value> {
    let resp: Value = gql_client()
        .post(format!("{}/api/graphql", norm(base)))
        .json(&json!({ "query": query, "variables": vars }))
        .send()?
        .error_for_status()?
        .json()?;
    if let Some(errs) = resp.get("errors").and_then(|e| e.as_array()).filter(|e| !e.is_empty()) {
        let msg = errs[0]["message"].as_str().unwrap_or("GraphQL error");
        let msg = msg.lines().next().unwrap_or(msg);
        return Err(anyhow!(friendly_server_error(msg)));
    }
    Ok(resp["data"].clone())
}

const MANGA_FIELDS: &str = "id title thumbnailUrl description author artist genre status";
const EXT_FIELDS: &str = "pkgName name lang versionName isInstalled hasUpdate isObsolete contentWarning";

pub fn list_sources(base: &str) -> Result<Vec<SourceInfo>> {
    let d = gql(base, "{ sources { nodes { id name lang supportsLatest contentWarning } } }", json!({}))?;
    Ok(d["sources"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let lang = jstr(&s["lang"]);
            SourceInfo {
                id: format!("tachidesk:{}", jstr(&s["id"])),
                name: jstr(&s["name"]),
                lang: if lang == "localsourcelang" { "local".into() } else { lang },
                latest: s["supportsLatest"].as_bool().unwrap_or(false),
                nsfw: s["contentWarning"] == "NSFW",
                ext_pkg: String::new(),
                needs_server: false,
            }
        })
        .collect())
}

fn parse_ext(e: &Value) -> ExtInfo {
    ExtInfo {
        name: jstr(&e["name"]),
        pkg: jstr(&e["pkgName"]),
        lang: jstr(&e["lang"]),
        version: jstr(&e["versionName"]),
        installed: e["isInstalled"].as_bool().unwrap_or(false),
        has_update: e["hasUpdate"].as_bool().unwrap_or(false),
        obsolete: e["isObsolete"].as_bool().unwrap_or(false),
        nsfw: e["contentWarning"] == "NSFW",
    }
}

/// Refreshes the list from the extension stores (falls back to the cached list when offline).
pub fn list_extensions(base: &str) -> Result<Vec<ExtInfo>> {
    let fresh = gql(base, &format!("mutation {{ fetchExtensions(input: {{}}) {{ extensions {{ {EXT_FIELDS} }} }} }}"), json!({}));
    let list = match fresh {
        Ok(d) => d["fetchExtensions"]["extensions"].clone(),
        Err(_) => gql(base, &format!("{{ extensions {{ nodes {{ {EXT_FIELDS} }} }} }}"), json!({}))?["extensions"]["nodes"].clone(),
    };
    Ok(list.as_array().into_iter().flatten().map(parse_ext).collect())
}

/// action: "install" | "update" | "uninstall"
pub fn extension_action(base: &str, pkg: &str, action: &str) -> Result<()> {
    if !["install", "update", "uninstall"].contains(&action) {
        return Err(anyhow!("unknown action"));
    }
    gql(
        base,
        &format!("mutation($id: String!) {{ updateExtension(input: {{ id: $id, patch: {{ {action}: true }} }}) {{ extension {{ pkgName }} }} }}"),
        json!({ "id": pkg }),
    )?;
    Ok(())
}

pub fn list_stores(base: &str) -> Result<Vec<StoreInfo>> {
    let d = gql(base, "{ extensionStores { nodes { name indexUrl } } }", json!({}))?;
    Ok(d["extensionStores"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| StoreInfo { name: jstr(&s["name"]), url: jstr(&s["indexUrl"]) })
        .collect())
}

pub fn add_store(base: &str, url: &str) -> Result<()> {
    gql(base, "mutation($u: String!) { addExtensionStore(input: { indexUrl: $u }) { extensionStore { indexUrl } } }", json!({ "u": url.trim() }))?;
    Ok(())
}

pub fn remove_store(base: &str, url: &str) -> Result<()> {
    gql(base, "mutation($u: String!) { removeExtensionStore(input: { indexUrl: $u }) { extensionStore { indexUrl } } }", json!({ "u": url }))?;
    Ok(())
}

/// Canonical key for comparing store URLs: Suwayomi rewrites a legacy
/// `…/index.min.json` index URL to its `…/repo.json` form, so the two spellings
/// of the same repository must compare equal (case / trailing slash aside).
pub fn canonical_store_url(url: &str) -> String {
    let u = url.trim().trim_end_matches('/').to_lowercase();
    let mut u = u.split('?').next().unwrap_or(&u).to_string();
    // All published Keiyoushi hosts/paths are the same repository.
    for prefix in [
        "https://github.com/keiyoushi/extensions/raw/repo/",
        "https://raw.githubusercontent.com/keiyoushi/extensions/repo/",
        "https://raw.githubusercontent.com/keiyoushi/extensions-source/repo/",
        "https://keiyoushi.github.io/extensions-source/repo/",
        "https://keiyoushi.github.io/extensions/repo/",
    ] {
        if let Some(rest) = u.strip_prefix(prefix) {
            u = format!("keiyoushi-repo/{rest}");
            break;
        }
    }
    match u.strip_suffix("/index.min.json").or_else(|| u.strip_suffix("/index.pb")) {
        Some(base) => format!("{base}/repo.json"),
        None => u,
    }
}

/// The Keiyoushi extension repository — TachiPi's default store (restored
/// in 1.2.5+; it was briefly un-defaulted in 1.2.3). This is the URL
/// Keiyoushi currently publishes (the old `extensions-source/repo/…` URLs
/// 404); Suwayomi also accepts its `index.min.json`/`repo.json` spellings
/// and normalizes them to this form.
pub const KEIYOUSHI_STORE_URL: &str = "https://github.com/keiyoushi/extensions/raw/repo/index.pb";

/// Is this store the Keiyoushi repository (in any of its published forms:
/// raw.githubusercontent.com/keiyoushi/…, keiyoushi.github.io…, …/repo.json)?
pub fn is_keiyoushi_store(url: &str) -> bool {
    let u = url.trim().to_lowercase();
    u.split('/').any(|seg| seg == "keiyoushi" || seg.starts_with("keiyoushi."))
}

// Note: as of 1.2.5 the store reconcile never removes stores — Keiyoushi is
// the default store and is kept in whatever spelling the server already has,
// so there is deliberately no `stores_to_remove` helper.

/// Repositories that should be (re-)added to the server: the user's own
/// missing stores, plus the default Keiyoushi store whenever it is absent
/// (fresh install, server-data reset, or a spelling Suwayomi rewrote).
pub fn default_stores_to_add(user_added: &[String], present: &[StoreInfo]) -> Vec<String> {
    let mut out = stores_to_add(user_added, present);
    if !present.iter().any(|s| is_keiyoushi_store(&s.url)) && !out.iter().any(|u| is_keiyoushi_store(u)) {
        out.push(KEIYOUSHI_STORE_URL.to_string());
    }
    out
}

/// User-added repositories missing from the server (e.g. after a server-data
/// reset): these are re-added so a repository the user installed persists.
pub fn stores_to_add(user_added: &[String], present: &[StoreInfo]) -> Vec<String> {
    user_added
        .iter()
        .filter(|u| !u.trim().is_empty())
        .filter(|u| !present.iter().any(|s| canonical_store_url(u) == canonical_store_url(&s.url)))
        .cloned()
        .collect()
}

impl Suwayomi {
    pub fn new(base: &str, sid: &str) -> Self {
        Self { base: norm(base), sid: sid.to_string() }
    }

    fn abs(&self, u: &str) -> String {
        abs_url(&self.base, u)
    }

    fn parse(&self, m: &Value) -> MangaEntry {
        let status = jstr(&m["status"]).to_lowercase().replace('_', " ");
        let mut chars = status.chars();
        let status = chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default();
        let description = jstr(&m["description"]);
        MangaEntry {
            key: jstr(&m["id"]),
            title: jstr(&m["title"]),
            cover: m["thumbnailUrl"].as_str().filter(|s| !s.is_empty()).map(|u| self.abs(u)),
            related: crate::logic::related_from_description(&description),
            description,
            author: jstr(&m["author"]),
            artist: jstr(&m["artist"]),
            genres: m["genre"].as_array().into_iter().flatten().map(jstr).collect(),
            status: if status == "Unknown" { String::new() } else { status },
            season_number: -1.0,
        }
    }

    fn list(&self, kind: &str, page: u32, query: Option<&str>) -> Result<Listing> {
        let d = gql(
            &self.base,
            &format!("mutation($s: LongString!, $t: FetchSourceMangaType!, $p: Int!, $q: String) {{ fetchSourceManga(input: {{ source: $s, type: $t, page: $p, query: $q }}) {{ hasNextPage mangas {{ {MANGA_FIELDS} }} }} }}"),
            json!({ "s": self.sid, "t": kind, "p": page.max(1), "q": query }),
        )?;
        let r = &d["fetchSourceManga"];
        Ok((r["mangas"].as_array().into_iter().flatten().map(|m| self.parse(m)).collect(), r["hasNextPage"].as_bool().unwrap_or(false)))
    }

    fn id(key: &str) -> Result<i64> {
        key.parse::<i64>().map_err(|_| anyhow!("bad id {key}"))
    }
}

impl Source for Suwayomi {
    fn popular(&self, page: u32) -> Result<Listing> {
        self.list("POPULAR", page, None)
    }
    fn latest(&self, page: u32) -> Result<Listing> {
        self.list("LATEST", page, None)
    }
    fn search(&self, q: &str, page: u32) -> Result<Listing> {
        self.list("SEARCH", page, Some(q))
    }
    fn resolve_by_title(&self, title: &str) -> Result<Option<MangaEntry>> {
        // Exact-title hit from a search: gives a live key/cover for a series whose stored
        // Suwayomi id was deleted server-side. Comparison goes through valid_filename so a
        // downloads folder name ("Solo Leveling_ Ragnarok") matches the real title
        // ("Solo Leveling: Ragnarok") — illegal filename chars became '_' on disk.
        // Some sources don't return the series for its full exact title (or even long
        // prefixes of it), so fall back to each significant title word, longest first —
        // the exact-title requirement keeps it from picking a spin-off sharing a word.
        let want = crate::downloads::valid_filename(title.trim()).to_lowercase();
        let exact = |items: Vec<MangaEntry>| {
            items.into_iter().find(|m| crate::downloads::valid_filename(m.title.trim()).to_lowercase() == want)
        };
        let (items, _) = self.list("SEARCH", 1, Some(title))?;
        if let Some(m) = exact(items) {
            return Ok(Some(m));
        }
        let stop = ["the", "a", "an", "and", "of", "to", "in", "on", "is", "i'm", "im"];
        let mut words: Vec<&str> = title
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() >= 3 && !stop.contains(&w.to_lowercase().as_str()))
            .collect();
        words.sort_by_key(|w| std::cmp::Reverse(w.len()));
        words.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        for w in words {
            let (items, _) = self.list("SEARCH", 1, Some(w))?;
            if let Some(m) = exact(items) {
                return Ok(Some(m));
            }
        }
        Ok(None)
    }
    fn details(&self, key: &str) -> Result<MangaEntry> {
        let d = gql(
            &self.base,
            &format!("mutation($id: Int!) {{ fetchMangaAndChapters(input: {{ id: $id, fetchManga: true, fetchChapters: false }}) {{ manga {{ {MANGA_FIELDS} }} }} }}"),
            json!({ "id": Self::id(key)? }),
        )?;
        Ok(self.parse(&d["fetchMangaAndChapters"]["manga"]))
    }
    fn chapters(&self, key: &str) -> Result<Vec<ChapterEntry>> {
        let d = gql(
            &self.base,
            "mutation($id: Int!) { fetchMangaAndChapters(input: { id: $id, fetchManga: false, fetchChapters: true }) { chapters { id name chapterNumber scanlator uploadDate sourceOrder } } }",
            json!({ "id": Self::id(key)? }),
        )?;
        let mut out: Vec<(i64, ChapterEntry)> = d["fetchMangaAndChapters"]["chapters"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| {
                (
                    c["sourceOrder"].as_i64().unwrap_or(0),
                    ChapterEntry {
                        key: jstr(&c["id"]),
                        name: jstr(&c["name"]),
                        number: c["chapterNumber"].as_f64().unwrap_or(-1.0),
                        scanlator: jstr(&c["scanlator"]),
                        date: jstr(&c["uploadDate"]).parse::<i64>().unwrap_or(0) / 1000,
                        page: String::new(),
                        filler: false,
                        preview_url: String::new(),
                    },
                )
            })
            .collect();
        out.sort_by(|a, b| b.0.cmp(&a.0)); // highest source order = newest first
        Ok(out.into_iter().map(|x| x.1).collect())
    }
    fn pages(&self, _manga_key: &str, chapter_key: &str) -> Result<Vec<String>> {
        let d = gql(
            &self.base,
            "mutation($c: Int!) { fetchChapterPages(input: { chapterId: $c }) { pages } }",
            json!({ "c": Self::id(chapter_key)? }),
        )?;
        Ok(d["fetchChapterPages"]["pages"].as_array().into_iter().flatten().map(|p| self.abs(&jstr(p))).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fork_extension_errors_are_friendly() {
        // The four Todo.md server errors, verbatim -> plain language.
        let gen = friendly_server_error("Exception while fetching data (/updateExtension) : Unsupported anime extension generation 13.0 for eu.kanade.tachiyomi.animeextension.en.animekhor; this server supports extensions-lib 14 and 16 only");
        assert!(gen.contains("generation 13.0") && gen.contains("extensions-lib 14 and 16"), "{gen}");
        let dns = friendly_server_error("Exception while fetching data (/fetchSourceAnime) : No such host is known (anichan.net)");
        assert!(dns.contains("anichan.net") && dns.contains("couldn't be reached"), "{dns}");
        let stack = friendly_server_error("Exception while fetching data (/updateExtension) : Bad type on operand stack");
        assert!(stack.contains("incompatible"), "{stack}");
        let pref = friendly_server_error("Exception while fetching data (/updateExtension) : androidx/preference/PreferenceCategory");
        assert!(pref.contains("Preference"), "{pref}");
        // Unknown errors pass through untouched (e.g. source-not-found).
        let other = friendly_server_error("Exception while fetching data (/fetchSourceAnime) : Anime source 7055 not found");
        assert!(other.contains("not found"), "{other}");
        // Todo item: lateinit url crash from /fetchAnimeAndEpisodes.
        let late = friendly_server_error("Exception while fetching data (/fetchAnimeAndEpisodes) : lateinit property url has not been initialized");
        assert!(late.contains("couldn't load this anime") && late.contains("no playable URL"), "{late}");
        assert!(!late.contains("lateinit"), "{late}");
    }

    #[test]
    fn keiyoushi_detection_and_reconcile() {
        // Every published Keiyoushi spelling is detected…
        for u in [
            "https://raw.githubusercontent.com/keiyoushi/extensions-source/repo/index.min.json",
            "https://raw.githubusercontent.com/keiyoushi/extensions-source/repo/repo.json",
            "https://keiyoushi.github.io/extensions-source/repo/index.min.json",
            "HTTPS://RAW.GITHUBUSERCONTENT.COM/KEIYOUSHI/extensions-source/repo/repo.json",
            "https://github.com/keiyoushi/extensions/raw/repo/index.pb",
            "https://raw.githubusercontent.com/keiyoushi/extensions/repo/index.pb",
        ] {
            assert!(is_keiyoushi_store(u), "should detect: {u}");
        }
        // …and unrelated repositories are left alone.
        for u in [
            "https://raw.githubusercontent.com/someone-else/repo/index.min.json",
            "https://example.com/extensions/index.min.json",
            "https://notkeiyoushi.example.com/index.min.json",
        ] {
            assert!(!is_keiyoushi_store(u), "should not detect: {u}");
        }
        assert_eq!(
            canonical_store_url("https://raw.githubusercontent.com/keiyoushi/extensions-source/repo/index.min.json"),
            canonical_store_url("https://RAW.githubusercontent.com/keiyoushi/extensions-source/repo/repo.json/")
        );
        // Every published Keiyoushi host/path/index-file spelling is one repository.
        let canon = canonical_store_url(KEIYOUSHI_STORE_URL);
        for u in [
            "https://github.com/keiyoushi/extensions/raw/repo/index.pb",
            "https://github.com/keiyoushi/extensions/raw/repo/index.min.json",
            "https://github.com/keiyoushi/extensions/raw/repo/repo.json",
            "https://raw.githubusercontent.com/keiyoushi/extensions/repo/index.pb",
            "https://raw.githubusercontent.com/keiyoushi/extensions-source/repo/index.min.json",
            "https://keiyoushi.github.io/extensions-source/repo/index.min.json",
        ] {
            assert_eq!(canonical_store_url(u), canon, "should canonicalize: {u}");
        }

        let present = vec![
            StoreInfo { name: "Keiyoushi".into(), url: "https://raw.githubusercontent.com/keiyoushi/extensions-source/repo/repo.json".into() },
            StoreInfo { name: "Mine".into(), url: "https://example.com/mine/index.min.json".into() },
        ];
        // Missing user repositories are scheduled to be re-added; present ones are not.
        assert_eq!(stores_to_add(&["https://example.com/mine/index.min.json".into(), "https://example.com/gone/index.min.json".into()], &present), vec!["https://example.com/gone/index.min.json".to_string()]);
        assert!(stores_to_add(&["https://raw.githubusercontent.com/keiyoushi/extensions-source/repo/index.min.json".into()], &present).is_empty());
        // Default-store reconcile: Keiyoushi present (any spelling) → no add;
        // absent → the canonical default URL is scheduled, after user stores.
        assert!(default_stores_to_add(&[], &present).is_empty());
        let no_keiyoushi = vec![present[1].clone()];
        assert_eq!(default_stores_to_add(&["https://example.com/gone/index.min.json".into()], &no_keiyoushi), vec!["https://example.com/gone/index.min.json".to_string(), KEIYOUSHI_STORE_URL.to_string()]);
    }

    /// Needs a real Suwayomi-Server on 127.0.0.1:4567 with a series in its "Local source".
    /// See tools/live_test.sh.
    #[test]
    #[ignore]
    fn live_server() {
        let b = "http://127.0.0.1:4567";
        assert!(!list_stores(b).unwrap().is_empty());
        let exts = list_extensions(b).unwrap();
        assert!(exts.len() > 100, "got {}", exts.len());
        let md = exts.iter().find(|e| e.pkg.ends_with(".all.mangadex")).expect("mangadex ext");
        if !md.installed {
            extension_action(b, &md.pkg, "install").unwrap();
        }
        let srcs = list_sources(b).unwrap();
        assert!(srcs.iter().any(|s| s.id == "tachidesk:0" && s.lang == "local"));
        assert!(srcs.iter().filter(|s| s.name == "MangaDex").count() > 5);
        assert!(list_extensions(b).unwrap().iter().any(|e| e.pkg == md.pkg && e.installed));

        let src = Suwayomi::new(b, "0");
        let (items, _) = src.popular(1).unwrap();
        assert_eq!(items[0].title, "TestManga");
        assert!(items[0].cover.as_deref().unwrap().starts_with("http://127.0.0.1:4567/api/v1/manga/"));
        assert_eq!(src.search("Test", 1).unwrap().0.len(), 1);
        assert!(src.details(&items[0].key).is_ok());
        let ch = src.chapters(&items[0].key).unwrap();
        assert_eq!(ch.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Chapter 2", "Chapter 1"]);
        let pages = src.pages(&items[0].key, &ch[0].key).unwrap();
        assert_eq!(pages.len(), 3);
        let bytes = client().get(&pages[0]).send().unwrap().bytes().unwrap();
        assert_eq!(&bytes[..4], b"\x89PNG");
        extension_action(b, &md.pkg, "uninstall").unwrap();
    }
}
