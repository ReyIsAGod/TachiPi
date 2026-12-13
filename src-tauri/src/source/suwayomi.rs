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
    /// Repository this extension came from (Todo.md: show which repo an
    /// extension came from). "" when the server build lacks the fields.
    pub repo_url: String,
    pub repo_name: String,
    /// The publisher's APK URL for this exact store entry ("" when the
    /// server build lacks the field). Disambiguates duplicate packages
    /// across stores on update.
    pub apk_url: String,
    /// Version code (`versionCodeLong`) for duplicate-safe comparisons.
    pub code_long: i64,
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
/// data (/updateExtension) : Unsupported anime extension generation 13.0 â€¦",
/// "Bad type on operand stack", "androidx/preference/PreferenceCategory",
/// "No such host is known (anichan.net)") â€” each is really "this extension /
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
        return format!("This extension targets an unsupported Aniyomi format (generation {gen}) â€” the extension server supports extensions-lib {supported} only, so it can't be installed. Look for a newer build of this extension in the repository.");
    }
    if low.contains("bad type on operand stack") {
        return "This extension is incompatible with the extension server (its code uses instructions the server's loader rejects). It can't be installed on this server build â€” try a newer version of the extension, or update the extension server in Settings â†’ Extension server.".into();
    }
    if low.contains("androidx/preference") || low.contains("preferencecategory") {
        return "This extension needs AndroidX Preference classes that the extension server doesn't provide, so it can't be installed here. Try a newer version of the extension, or update the extension server in Settings â†’ Extension server.".into();
    }
    if let Some(host) = msg.split("No such host is known (").nth(1).and_then(|r| r.split(')').next()) {
        return format!("The source's site ({}) couldn't be reached â€” it may be down or its domain no longer resolves. Try again later, or pick a different source.", clean(host));
    }
    if low.contains("no such host") {
        return "The source's site couldn't be reached (domain not found) â€” it may be down. Try again later, or pick a different source.".into();
    }
    if low.contains("lateinit") {
        // The extension crashed on an uninitialized `url` field while
        // building its episode/anime list ("lateinit property url has not
        // been initialized" from /fetchAnimeAndEpisodes). The server-side
        // extension is broken for this series â€” say so plainly instead of
        // surfacing the raw Kotlin/UninitializedPropertyAccessException.
        return "This source couldn't load this anime â€” one of its episodes has no playable URL yet (the extension returned it without one). Try another episode or a different source.".into();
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
const EXT_FIELDS: &str = "pkgName name lang versionName versionCodeLong apkUrl isInstalled hasUpdate isObsolete contentWarning";
const EXT_REPO_FIELDS: &str = "storeIndexUrl extensionStore { name indexUrl }";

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
    let repo_url = e["storeIndexUrl"].as_str().filter(|s| !s.is_empty()).map(|s| s.to_string())
        .unwrap_or_else(|| jstr(&e["extensionStore"]["indexUrl"]));
    let repo_name = jstr(&e["extensionStore"]["name"]);
    ExtInfo {
        name: jstr(&e["name"]),
        pkg: jstr(&e["pkgName"]),
        lang: jstr(&e["lang"]),
        version: jstr(&e["versionName"]),
        installed: e["isInstalled"].as_bool().unwrap_or(false),
        has_update: e["hasUpdate"].as_bool().unwrap_or(false),
        obsolete: e["isObsolete"].as_bool().unwrap_or(false),
        nsfw: e["contentWarning"] == "NSFW",
        repo_url,
        repo_name,
        apk_url: jstr(&e["apkUrl"]),
        code_long: e["versionCodeLong"].as_i64().unwrap_or(0),
    }
}

/// Does this server build's Extension type carry store fields
/// (`storeIndexUrl` / `extensionStore`)? Older builds reject unknown
/// fields, so probe once via introspection and fall back to the plain
/// field set (repo info then comes back empty â€” labeling only).
fn ext_repo_fields_supported(base: &str) -> bool {
    use std::sync::OnceLock;
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        let d = gql(base, "query { __type(name: \"ExtensionType\") { fields { name } } }", json!({}));
        match d {
            Ok(v) => v["__type"]["fields"]
                .as_array()
                .map(|fs| fs.iter().any(|f| f["name"] == "storeIndexUrl" || f["name"] == "extensionStore"))
                .unwrap_or(false),
            Err(_) => false,
        }
    })
}

/// Keep only the latest build per package (Todo.md): when the same
/// package is published by several stores at different versions, show
/// just the newest. "Latest" = highest version code, then highest
/// version name, then an installed entry. Index order breaks final
/// ties (stable).
pub fn dedupe_latest_exts(list: Vec<ExtInfo>) -> Vec<ExtInfo> {
    let mut best: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (i, e) in list.iter().enumerate() {
        match best.get(&e.pkg) {
            None => {
                best.insert(e.pkg.clone(), i);
            }
            Some(&j) => {
                let cur = &list[j];
                let wins = (e.code_long, e.version.as_str(), e.installed)
                    > (cur.code_long, cur.version.as_str(), cur.installed);
                if wins {
                    best.insert(e.pkg.clone(), i);
                }
            }
        }
    }
    let keep: std::collections::HashSet<usize> = best.into_values().collect();
    list.into_iter().enumerate().filter(|(i, _)| keep.contains(i)).map(|(_, e)| e).collect()
}

/// Refreshes the list from the extension stores (falls back to the cached list when offline).
pub fn list_extensions(base: &str) -> Result<Vec<ExtInfo>> {
    let fields = if ext_repo_fields_supported(base) {
        format!("{EXT_FIELDS} {EXT_REPO_FIELDS}")
    } else {
        EXT_FIELDS.to_string()
    };
    let fresh = gql(base, &format!("mutation {{ fetchExtensions(input: {{}}) {{ extensions {{ {fields} }} }} }}"), json!({}));
    let list = match fresh {
        Ok(d) => d["fetchExtensions"]["extensions"].clone(),
        Err(_) => gql(base, &format!("{{ extensions {{ nodes {{ {fields} }} }} }}"), json!({}))?["extensions"]["nodes"].clone(),
    };
    Ok(list.as_array().into_iter().flatten().map(parse_ext).collect())
}

/// Does this server error mean "the store entry you picked has the same
/// version code as the installed build — an in-place update is refused,
/// reinstall instead"? (Duplicate packages across repos, e.g. Anikage
/// 14.x in Yuzono vs 16.x in Salmanbappi with the same versionCode.)
pub fn is_same_version_refusal(msg: &str) -> bool {
    let low = msg.to_lowercase();
    low.contains("same version") || low.contains("reinstall instead")
}

/// action: "install" | "update" | "uninstall". `apk_url` (when known)
/// favours the clicked store entry among duplicates: the server keys
/// extensions by bare package, so with the same package in two stores
/// it resolves one entry (and updates that one). When the clicked row
/// is the newer build but the server-side entry is the older duplicate,
/// an update cannot land — uninstall + reinstall so the newest build
/// replaces the old one instead of silently keeping it. The same
/// fallback covers the server's same-versionCode refusal.
pub fn extension_action(base: &str, pkg: &str, action: &str, apk_url: Option<&str>) -> Result<()> {
    if !["install", "update", "uninstall"].contains(&action) {
        return Err(anyhow!("unknown action"));
    }
    let want = apk_url.unwrap_or("").trim();
    if action == "update" && !want.is_empty() {
        if let Ok(list) = list_extensions(base) {
            if let Some(clicked) = list.iter().find(|e| e.pkg == pkg && e.apk_url == want) {
                let installed_code = list.iter().filter(|e| e.pkg == pkg && e.installed).map(|e| e.code_long).max();
                if let Some(code) = installed_code {
                    if clicked.code_long > code {
                        // Newer build lives in another store entry than
                        // the one the server resolved for this package:
                        // replace the installed build with the clicked one.
                        let _ = extension_action_raw(base, pkg, "uninstall");
                        extension_action_raw(base, pkg, "install")?;
                        return Ok(());
                    }
                }
            }
        }
    }
    match extension_action_raw(base, pkg, action) {
        Ok(()) => Ok(()),
        Err(e) if action == "update" && is_same_version_refusal(&e.to_string()) => {
            // The server's resolved entry has the same versionCode as the
            // installed build (duplicate package in another repo), so it
            // refuses the update. Reinstall so the clicked build lands.
            let _ = extension_action_raw(base, pkg, "uninstall");
            extension_action_raw(base, pkg, "install")
        }
        Err(e) => Err(e),
    }
}

fn extension_action_raw(base: &str, pkg: &str, action: &str) -> Result<()> {
    gql(
        base,
        &format!("mutation($id: String!) {{ updateExtension(input: {{ id: $id, patch: {{ {action}: true }} }}) {{ extension {{ pkgName }} }} }}"),
        json!({ "id": pkg }),
    )?;
    Ok(())
}

/// Pure duplicate-resolution core (unit-tested): among the entries
/// sharing `pkg`, prefer an `apk_url` match, then the highest version
/// code; a lone entry always wins.
pub fn pick_extension_id(list: &[ExtInfo], pkg: &str, want_apk_url: &str) -> Option<String> {
    let cands: Vec<&ExtInfo> = list.iter().filter(|e| e.pkg == pkg).collect();
    match cands.len() {
        0 => None,
        _ => {
            if !want_apk_url.is_empty() {
                let mut m: Vec<&ExtInfo> = cands.iter().filter(|e| e.apk_url == want_apk_url).cloned().collect();
                if !m.is_empty() {
                    m.sort_by_key(|e| std::cmp::Reverse(e.code_long));
                    return Some(m[0].pkg.clone());
                }
            }
            let mut v: Vec<&ExtInfo> = cands;
            v.sort_by_key(|e| std::cmp::Reverse(e.code_long));
            Some(v[0].pkg.clone())
        }
    }
}

/// (pkg, version code) for every entry the server currently lists —
/// used to tell a real duplicate-name update from a stale-code refusal.
pub fn list_extension_builds(base: &str) -> Result<Vec<(String, i64)>> {
    Ok(list_extensions(base)?.into_iter().map(|e| (e.pkg, e.code_long)).collect())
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
/// `â€¦/index.min.json` index URL to its `â€¦/repo.json` form, so the two spellings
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

/// The Keiyoushi extension repository â€” TachiPi's default store (restored
/// in 1.2.5+; it was briefly un-defaulted in 1.2.3). This is the URL
/// Keiyoushi currently publishes (the old `extensions-source/repo/â€¦` URLs
/// 404); Suwayomi also accepts its `index.min.json`/`repo.json` spellings
/// and normalizes them to this form.
pub const KEIYOUSHI_STORE_URL: &str = "https://github.com/keiyoushi/extensions/raw/repo/index.pb";

/// Is this store the Keiyoushi repository (in any of its published forms:
/// raw.githubusercontent.com/keiyoushi/â€¦, keiyoushi.github.ioâ€¦, â€¦/repo.json)?
pub fn is_keiyoushi_store(url: &str) -> bool {
    let u = url.trim().to_lowercase();
    u.split('/').any(|seg| seg == "keiyoushi" || seg.starts_with("keiyoushi."))
}

// Note: as of 1.2.5 the store reconcile never removes stores â€” Keiyoushi is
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
        // ("Solo Leveling: Ragnarok") â€” illegal filename chars became '_' on disk.
        // Some sources don't return the series for its full exact title (or even long
        // prefixes of it), so fall back to each significant title word, longest first â€”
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

    fn ext(pkg: &str, code: i64, apk: &str) -> ExtInfo {
        ExtInfo {
            name: "Site".into(), pkg: pkg.into(), lang: "en".into(), version: "1".into(),
            installed: false, has_update: false, obsolete: false, nsfw: false,
            repo_url: String::new(), repo_name: String::new(), apk_url: apk.into(), code_long: code,
        }
    }

    /// The Anikage duplicate case: same package in two repos (14.x /
    /// 16.x) with the same versionCode — the server refuses the update
    /// with "can't be updated to the same version. Reinstall instead".
    #[test]
    fn same_version_refusal_detected() {
        let msg = "Exception while fetching data (/updateExtension) : Anime extension can't be updated to the same version. Reinstall instead";
        assert!(is_same_version_refusal(msg));
        assert!(is_same_version_refusal("SAME VERSION refused"));
        assert!(!is_same_version_refusal("Unsupported anime extension generation 13.0"));
        assert!(!is_same_version_refusal("already installed"));
    }

    /// Todo.md: duplicates across stores collapse to the LATEST version
    /// only — highest code wins even when it appears later in the list.
    #[test]
    fn dedupe_keeps_latest_version_only() {
        let mut older = ext("eu.test.site", 10, "https://a.example/site.apk");
        older.version = "14.10".into();
        let mut newer = ext("eu.test.site", 11, "https://b.example/site.apk");
        newer.version = "16.11".into();
        let other = ext("eu.test.other", 1, "https://a.example/other.apk");
        for list in [vec![older.clone(), newer.clone(), other.clone()], vec![newer.clone(), older.clone(), other.clone()]] {
            let out = dedupe_latest_exts(list);
            assert_eq!(out.len(), 2, "one row per package");
            let site = out.iter().find(|e| e.pkg == "eu.test.site").unwrap();
            assert_eq!(site.code_long, 11);
            assert_eq!(site.version, "16.11");
        }
    }

    /// Duplicate packages (same pkg in two stores): the clicked entry's
    /// APK wins; without a hint the newest build wins over list order.
    #[test]
    fn duplicate_extension_resolution() {
        let list = vec![
            ext("eu.test.site", 5, "https://a.example/site.apk"),
            ext("eu.test.site", 9, "https://b.example/site.apk"),
            ext("eu.test.other", 1, "https://a.example/other.apk"),
        ];
        assert_eq!(pick_extension_id(&list, "eu.test.site", "https://a.example/site.apk").as_deref(), Some("eu.test.site"));
        assert_eq!(pick_extension_id(&list, "eu.test.site", ""), Some("eu.test.site".to_string()));
        assert_eq!(pick_extension_id(&list, "eu.test.other", ""), Some("eu.test.other".to_string()));
        assert_eq!(pick_extension_id(&list, "eu.test.gone", ""), None);
    }

    #[test]
    fn keiyoushi_detection_and_reconcile() {
        // Every published Keiyoushi spelling is detectedâ€¦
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
        // â€¦and unrelated repositories are left alone.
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
        // Default-store reconcile: Keiyoushi present (any spelling) â†’ no add;
        // absent â†’ the canonical default URL is scheduled, after user stores.
        assert!(default_stores_to_add(&[], &present).is_empty());
        let no_keiyoushi = vec![present[1].clone()];
        assert_eq!(default_stores_to_add(&["https://example.com/gone/index.min.json".into()], &no_keiyoushi), vec!["https://example.com/gone/index.min.json".to_string(), KEIYOUSHI_STORE_URL.to_string()]);
    }

}
