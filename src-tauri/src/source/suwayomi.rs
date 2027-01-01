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
    /// Server source ids (`tachidesk:<id>`) this package provides, when the
    /// server build exposes Extension.sources — empty otherwise. This is
    /// the only server-side pkg→sources mapping, and the Hidden partition
    /// bookkeeping for comics extensions keys off it.
    pub source_ids: Vec<String>,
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
fn extract_host(msg: &str) -> Option<String> {
    // "(db.videasy.to)" parenthesized at the end, or "UnknownHostException: db.videasy.to".
    if let Some(rest) = msg.rsplit('(').next() {
        if let Some(h) = rest.strip_suffix(')') {
            let h = h.trim();
            if h.contains('.') && !h.contains(char::is_whitespace) {
                return Some(h.to_string());
            }
        }
    }
    let low = msg.to_lowercase();
    for marker in ["unknownhostexception:", "failed to resolve ", "resolve "] {
        if let Some(i) = low.find(marker) {
            let tail = msg[i + marker.len()..].trim();
            let tok = tail
                .split(|c: char| c.is_whitespace() || c == ':' || c == '"')
                .next()
                .unwrap_or("");
            if tok.contains('.') {
                return Some(tok.trim_matches('"').to_string());
            }
        }
    }
    None
}

fn http_error_code(low: &str) -> Option<u16> {
    for p in ["http error ", "http status ", "status code ", "http "] {
        if let Some(i) = low.find(p) {
            let tail = &low[i + p.len()..];
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.len() == 3 {
                if let Ok(c) = digits.parse() {
                    return Some(c);
                }
            }
        }
    }
    None
}

pub fn friendly_server_error(msg: &str) -> String {
    let low = msg.to_lowercase();
    let clean = |s: &str| s.trim().trim_matches('"').to_string();
    // Our own GraphQL endpoint unreachable (transport-level reqwest error).
    if (low.contains("127.0.0.1") || low.contains("localhost"))
        && (low.contains("connection refused") || low.contains("error sending request"))
    {
        return "Couldn't reach the extension server — is it running? Start it in Settings → Extension servers.".into();
    }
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
    if low.contains("cloudflare bypass") {
        return "This source is behind Cloudflare and the server's bypass (FlareSolverr) is off, so the server can't get past it. Run FlareSolverr locally (server.conf: server.flareSolverrEnabled), or pick a different source.".into();
    }
    if low.contains("webview solve produced no cookies") || (low.contains("cloudflare") && low.contains("no cookies")) {
        return "The source's Cloudflare check blocked the server's built-in browser (WebView solve returned no cookies). Try again in a bit, or pick a different source — some sites block automated browsers entirely.".into();
    }
    if low.contains("please enter the token")
        || low.contains("enter api key")
        || low.contains("token in extension settings")
        || low.contains("api key in extension settings")
        || low.contains("manually added if not logged in")
        || low.contains("not logged in")
    {
        return "This source needs a token/API key or a login from its own site. The extension server doesn't expose an editor for extension settings here, so this source can't be used in TachiPi yet — pick a source that doesn't require a key.".into();
    }
    if low.contains("unknownhost")
        || low.contains("hostname resolution")
        || low.contains("failed to resolve")
        || low.contains("name or service not known")
        || low.contains("nodename nor servname")
        || low.contains("temporary failure in name resolution")
    {
        return match extract_host(msg) {
            Some(h) => format!("The source's site ({h}) couldn't be reached — its domain didn't resolve. It may be down; try again later, or pick a different source."),
            None => "The source's site couldn't be reached — its domain didn't resolve. It may be down; try again later, or pick a different source.".into(),
        };
    }
    if let Some(rest) = low.split("failed to connect to ").nth(1) {
        let tok = rest.split_whitespace().next().unwrap_or("");
        let host = tok.split('/').next().unwrap_or(tok);
        let host = host.split(':').next().unwrap_or(host);
        if !host.is_empty() {
            return format!("Couldn't connect to the source's host ({}) — it refused or dropped the connection. Try again later, or pick a different source or server.", clean(host));
        }
    }
    if low.contains("connection reset") {
        return "The connection to the source was reset mid-request — usually transient. Try again, or pick a different source or server.".into();
    }
    if low.contains("waktu habis") || low.contains("timed out") || low.contains("timeout") {
        return "The source took too long to respond (timed out). Try again — if it keeps timing out, pick a different server or source.".into();
    }
    if let Some(code) = http_error_code(&low) {
        return match code {
            403 => "The source's site refused the request (HTTP 403) — usually bot/Cloudflare protection. Try again later, or pick a different source.".into(),
            400 => "The source's site returned HTTP 400 for this request — the extension may be outdated or the site changed. Try again later, or pick a different source.".into(),
            404 => "The source's site returned HTTP 404 — that page/episode no longer exists there. Pick a different source or server.".into(),
            c => format!("The source's site returned HTTP {c}. Try again later, or pick a different source."),
        };
    }
    let core = msg.rsplit(") : ").next().unwrap_or(msg).trim();
    if core.to_lowercase() == "no result" {
        return "The source returned no playable videos for this episode — try a different server (hoster), or another source.".into();
    }
    if !core.is_empty() && !core.contains(char::is_whitespace) && core.contains('.') && core.len() <= 80 && !core.contains('/') && !core.contains(':') {
        return format!("The source ({}) couldn't be fetched — the extension reported only its domain, so the site is likely down or blocking the server. Try again later, or pick a different source.", clean(core));
    }
    msg.to_string()
}

/// Runs a GraphQL query/mutation and returns `data`. GraphQL-level errors
/// become `Err` (friendly-mapped). Read-style fetch operations retry
/// transient network failures twice (DNS hiccups, resets, source
/// timeouts); writes like installs are never retried.
pub fn gql(base: &str, query: &str, vars: Value) -> Result<Value> {
    let retryable = query.contains("fetch");
    let mut attempt = 0;
    loop {
        attempt += 1;
        match gql_once(base, query, &vars) {
            Ok(v) => return Ok(v),
            Err(raw) => {
                if retryable && attempt < 3 && is_transient(&raw) {
                    std::thread::sleep(std::time::Duration::from_millis(if attempt == 1 { 700 } else { 1800 }));
                    continue;
                }
                return Err(anyhow!(friendly_server_error(&raw)));
            }
        }
    }
}

fn is_transient(raw: &str) -> bool {
    let low = raw.to_lowercase();
    [
        "timed out",
        "timeout",
        "waktu habis",
        "unknownhost",
        "hostname resolution",
        "failed to resolve",
        "name or service not known",
        "no such host",
        "nodename nor servname",
        "temporary failure in name resolution",
        "failed to connect",
        "connection reset",
        "connection refused",
        "connection closed",
        "broken pipe",
        "temporarily unavailable",
        "http error 502",
        "http error 503",
        "http error 429",
        "http 502",
        "http 503",
        "http 429",
        "network is unreachable",
    ]
    .iter()
    .any(|p| low.contains(p))
}

fn gql_once(base: &str, query: &str, vars: &Value) -> std::result::Result<Value, String> {
    let resp: Value = gql_client()
        .post(format!("{}/api/graphql", norm(base)))
        .json(&json!({ "query": query, "variables": vars }))
        .send()
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?
        .json()
        .map_err(|e| e.to_string())?;
    if let Some(errs) = resp.get("errors").and_then(|e| e.as_array()).filter(|e| !e.is_empty()) {
        let msg = errs[0]["message"].as_str().unwrap_or("GraphQL error");
        return Err(msg.lines().next().unwrap_or(msg).to_string());
    }
    Ok(resp["data"].clone())
}

const MANGA_FIELDS: &str = "id title thumbnailUrl description author artist genre status";
const EXT_FIELDS: &str = "pkgName name lang versionName versionCodeLong apkUrl isInstalled hasUpdate isObsolete contentWarning";
const EXT_REPO_FIELDS: &str = "storeIndexUrl extensionStore { name indexUrl }";

/// A url-ish field on the server's Source type (baseUrl / siteUrl / …),
/// when the build exposes one: it becomes the source's WebView site.
/// Probed once via introspection like `ext_repo_fields_supported`;
/// upstream builds expose none, and the UI then asks for the site URL
/// once and remembers it.
pub fn source_site_field(base: &str, type_name: &str, cache: &'static OnceLock<Option<String>>) -> Option<String> {
    cache
        .get_or_init(|| {
            let d = gql(base, &format!("query {{ __type(name: \"{type_name}\") {{ fields {{ name }} }} }}"), json!({})).ok()?;
            let fields: Vec<String> = d["__type"]["fields"]
                .as_array()
                .map(|fs| fs.iter().filter_map(|f| f["name"].as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default();
            for cand in ["baseUrl", "siteUrl", "url", "homeUrl", "homepage", "website"] {
                if fields.iter().any(|f| f == cand) {
                    return Some(cand.to_string());
                }
            }
            None
        })
        .clone()
}

pub fn list_sources(base: &str) -> Result<Vec<SourceInfo>> {
    static SITE_FIELD: OnceLock<Option<String>> = OnceLock::new();
    let site_field = source_site_field(base, "SourceType", &SITE_FIELD);
    let site_sel = site_field.as_deref().map(|f| format!(" {f}")).unwrap_or_default();
    let d = gql(base, &format!("{{ sources {{ nodes {{ id name lang supportsLatest contentWarning{site_sel} }} }} }}"), json!({}))?;
    Ok(d["sources"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let lang = jstr(&s["lang"]);
            let site_url = site_field.as_deref().map(|f| jstr(&s[f])).unwrap_or_default();
            SourceInfo {
                id: format!("tachidesk:{}", jstr(&s["id"])),
                name: jstr(&s["name"]),
                lang: if lang == "localsourcelang" { "local".into() } else { lang },
                latest: s["supportsLatest"].as_bool().unwrap_or(false),
                nsfw: s["contentWarning"] == "NSFW",
                ext_pkg: String::new(),
                needs_server: false,
                site_url,
            }
        })
        .collect())
}

fn parse_ext(e: &Value) -> ExtInfo {
    let repo_url = e["storeIndexUrl"].as_str().filter(|s| !s.is_empty()).map(|s| s.to_string())
        .unwrap_or_else(|| jstr(&e["extensionStore"]["indexUrl"]));
    let repo_name = jstr(&e["extensionStore"]["name"]);
    // Extension.sources { id } — present only when the query asked for it
    // (probed below). Entries may be objects or bare ids depending on build.
    let source_ids = e["sources"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|s| {
                    // ids arrive as strings on most builds, numbers on some.
                    let raw = s.as_str().map(|x| x.to_string())
                        .or_else(|| s["id"].as_str().map(|x| x.to_string()))
                        .or_else(|| s["id"].as_i64().map(|n| n.to_string()))
                        .or_else(|| s.as_i64().map(|n| n.to_string()))?;
                    let raw = raw.trim();
                    if raw.is_empty() {
                        None
                    } else if let Some(rest) = raw.strip_prefix("tachidesk:") {
                        Some(format!("tachidesk:{rest}"))
                    } else {
                        Some(format!("tachidesk:{raw}"))
                    }
                })
                .collect()
        })
        .unwrap_or_default();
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
        source_ids,
    }
}

/// Does this server build's Extension type carry store fields
/// (`storeIndexUrl` / `extensionStore`)? Older builds reject unknown
/// fields, so probe once via introspection and fall back to the plain
/// field set (repo info then comes back empty — labeling only).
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

/// Does this server build's Extension type carry per-extension `sources`
/// (id/name/lang)? Probed once via introspection like the repo fields, so
/// older builds simply return no mapping (callers fall back to install-time
/// source diffs).
fn ext_sources_supported(base: &str) -> bool {
    use std::sync::OnceLock;
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        let d = gql(base, "query { __type(name: \"ExtensionType\") { fields { name } } }", json!({}));
        match d {
            Ok(v) => v["__type"]["fields"]
                .as_array()
                .map(|fs| fs.iter().any(|f| f["name"] == "sources"))
                .unwrap_or(false),
            Err(_) => false,
        }
    })
}

/// Refreshes the list from the extension stores (falls back to the cached list when offline).
pub fn list_extensions(base: &str) -> Result<Vec<ExtInfo>> {
    let mut fields = if ext_repo_fields_supported(base) {
        format!("{EXT_FIELDS} {EXT_REPO_FIELDS}")
    } else {
        EXT_FIELDS.to_string()
    };
    if ext_sources_supported(base) {
        fields.push_str(" sources { id }");
    }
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

// Note: the store reconcile never removes stores either - a repository
// only ever appears when the user adds it (Settings > Extension
// servers), and re-adding a user store the server lost is handled by
// stores_to_add below. There is deliberately no default store and no
// stores_to_remove helper.
// (default_stores_to_add removed: no repository is added by default;
// the startup reconcile only re-adds stores the user added themselves.)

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
    fn user_reported_source_errors_are_friendly() {
        let cases: &[(&str, &[&str])] = &[
            ("Exception while fetching data (/fetchSourceAnime) : Cloudflare bypass currently disabled", &["FlareSolverr"]),
            ("Exception while fetching data (/fetchSourceAnime) : Cloudflare WebView solve produced no cookies for https://cinemacity.cc/f/sort=news_read/order=desc/", &["no cookies"]),
            ("Exception while fetching data (/fetchSourceAnime) : This is usually a temporary error during hostname resolution and means that the local server did not receive a response from an authoritative server (db.videasy.to)", &["db.videasy.to", "couldn't be reached"]),
            ("Exception while fetching data (/fetchHosterVideos) : : Waktu habis (10d)", &["timed out"]),
            ("Exception while fetching data (/fetchSourceAnime) : Please enter the token in extension settings.", &["token/API key"]),
            ("Exception while fetching data (/fetchSourceAnime) : Please enter api key in extension settings", &["token/API key"]),
            ("Exception while fetching data (/fetchSourceAnime) : Addons must be manually added if not logged in", &["token/API key"]),
            ("Exception while fetching data (/fetchSourceAnime) : Failed to connect to flixhub.net/103.123.169.192:443", &["flixhub.net", "Couldn't connect"]),
            ("Exception while fetching data (/fetchSourceAnime) : HTTP error 400", &["400"]),
            ("Exception while fetching data (/fetchSourceAnime) : hdmovix.cc", &["hdmovix.cc", "couldn't be fetched"]),
            ("Exception while fetching data (/fetchSourceAnime) : Cloudflare WebView solve produced no cookies for https://nepu.io/discovery?filter=null&page=1", &["no cookies"]),
            ("Exception while fetching data (/fetchSourceAnime) : HTTP error 403", &["403"]),
            ("Exception while fetching data (/fetchSourceAnime) : Connection reset", &["reset"]),
            ("No result", &["no playable videos"]),
            ("error sending request for url (http://127.0.0.1:4567/api/graphql): error trying to connect: tcp connect error: Connection refused (os error 10061)", &["extension server", "Settings"]),
        ];
        for (raw, needles) in cases {
            let out = friendly_server_error(raw);
            for n in *needles {
                assert!(out.contains(n), "{raw:?} -> {out:?} missing {n}");
            }
        }
        assert!(is_transient("Waktu habis (10d)"));
        assert!(is_transient("Connection reset"));
        assert!(is_transient("Failed to connect to flixhub.net/103.123.169.192:443"));
        assert!(!is_transient("Cannot query field \"x\" on type \"Query\""));
        assert!(!is_transient("Anime source 7055 not found"));
    }

    #[test]
    fn parse_ext_reads_source_ids() {
        let v = json!({
            "name": "Site", "pkgName": "eu.test", "lang": "en", "versionName": "1.0",
            "versionCodeLong": 5, "isInstalled": true, "contentWarning": "SAFE",
            "sources": [{ "id": "123" }, { "id": "tachidesk:456" }, "789", { "id": 42 }, { "name": "no id" }]
        });
        let e = parse_ext(&v);
        assert_eq!(e.source_ids, vec!["tachidesk:123", "tachidesk:456", "tachidesk:789", "tachidesk:42"]);
        assert!(e.installed);
        // No sources field (older build / unprobed query): empty, never a panic.
        let v2 = json!({ "name": "S", "pkgName": "eu.x", "versionCodeLong": 1 });
        assert!(parse_ext(&v2).source_ids.is_empty());
    }

    fn ext(pkg: &str, code: i64, apk: &str) -> ExtInfo {
        ExtInfo {
            name: "Site".into(), pkg: pkg.into(), lang: "en".into(), version: "1".into(),
            installed: false, has_update: false, obsolete: false, nsfw: false,
            repo_url: String::new(), repo_name: String::new(), apk_url: apk.into(), code_long: code,
            source_ids: vec![],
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

    #[test]
    fn keiyoushi_detection_and_reconcile() {
        // Every published Keiyoushi spelling canonicalizes to one repository
        // (dedup recognition only - with no default store, a user-added
        // Keiyoushi in any spelling is recognized as already present).
        let canon = canonical_store_url("https://github.com/keiyoushi/extensions/raw/repo/index.pb");
        for u in [
            "https://raw.githubusercontent.com/keiyoushi/extensions-source/repo/index.min.json",
            "https://raw.githubusercontent.com/keiyoushi/extensions-source/repo/repo.json",
            "https://keiyoushi.github.io/extensions-source/repo/index.min.json",
            "HTTPS://RAW.GITHUBUSERCONTENT.COM/KEIYOUSHI/extensions-source/repo/repo.json",
            "https://github.com/keiyoushi/extensions/raw/repo/index.pb",
            "https://raw.githubusercontent.com/keiyoushi/extensions/repo/index.pb",
        ] {
            assert_eq!(canonical_store_url(u), canon, "should canonicalize: {u}");
        }
        // ...and unrelated repositories do not collide with it.
        for u in [
            "https://raw.githubusercontent.com/someone-else/repo/index.min.json",
            "https://example.com/extensions/index.min.json",
            "https://notkeiyoushi.example.com/index.min.json",
        ] {
            assert_ne!(canonical_store_url(u), canon, "should not canonicalize to Keiyoushi: {u}");
        }
        assert_eq!(
            canonical_store_url("https://raw.githubusercontent.com/keiyoushi/extensions-source/repo/index.min.json"),
            canonical_store_url("https://RAW.githubusercontent.com/keiyoushi/extensions-source/repo/repo.json/")
        );
        // Every published Keiyoushi host/path/index-file spelling is one repository.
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
        // No default store anymore: with nothing user-added, nothing is
        // scheduled — even when Keiyoushi is absent from the server.
        assert!(stores_to_add(&[], &present).is_empty());
        let no_keiyoushi = vec![present[1].clone()];
        assert_eq!(stores_to_add(&["https://example.com/gone/index.min.json".into()], &no_keiyoushi), vec!["https://example.com/gone/index.min.json".to_string()]);
    }

}
