//! Per-source WebView windows (the TachiyomiJ2K-style "open source in
//! WebView" flow): each source gets its own browser window + persistent
//! profile directory under `<data>/webview-profiles/<host>`, so the user
//! can log in / pass a Cloudflare check interactively. Cookies captured
//! from that store are shared with the fetches TachiPi itself makes
//! (reader/cover images, page downloads, MangaDex) and with the LN
//! host's Node fetch, and the LN host's `fetchViaWebview` is bridged to
//! a window here (see `spawn_bridge`). Suwayomi/Aniyomi catalogue
//! fetches happen server-side in the JVM Suwayomi process (its fork has
//! its own CEF Cloudflare solve, the `anime_webview` setting), so those
//! don't consume these cookies.
use crate::db::Db;
use crate::state::AppState;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

pub const LABEL_PREFIX: &str = "srcwebview-";
const CHROME_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36";
const COOKIE_KEY_PREFIX: &str = "webview_cookies:";
const SITE_KEY_PREFIX: &str = "webview_site:";

// ---------- captured-cookie store (host -> "a=b; c=d") ----------

fn store() -> &'static RwLock<HashMap<String, String>> {
    static S: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();
    S.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Loads the persisted per-host cookie headers into the in-memory store
/// (called once from `AppState::new`).
pub fn init_from_db(db: &Db) {
    let mut map = HashMap::new();
    for (k, v) in db.settings_with_prefix(COOKIE_KEY_PREFIX) {
        if let Some(host) = k.strip_prefix(COOKIE_KEY_PREFIX) {
            if !v.trim().is_empty() {
                map.insert(host.to_string(), v);
            }
        }
    }
    *store().write().unwrap() = map;
}

/// Cookie header for a URL: entries keyed by the exact host, plus any
/// parent-domain entries (a cookie captured for `example.com` applies to
/// `sub.example.com`, not the other way round).
pub fn cookies_for_url(url: &str) -> Option<String> {
    let host = host_of(url)?;
    let map = store().read().unwrap();
    let mut hits: Vec<(&String, &String)> = map
        .iter()
        .filter(|(h, v)| !v.trim().is_empty() && (h.as_str() == host || host.ends_with(&format!(".{h}"))))
        .collect();
    // Most specific (longest) host first.
    hits.sort_by_key(|(h, _)| std::cmp::Reverse(h.len()));
    if hits.is_empty() {
        return None;
    }
    Some(hits.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>().join("; "))
}

pub fn has_cookies_for_host(host: &str) -> bool {
    store().read().unwrap().get(host).is_some_and(|v| !v.trim().is_empty())
}

/// Persists one host's cookie header (empty clears it) in memory + DB.
/// Returns true when the stored value actually changed (the caller then
/// rewrites the JSON file the LN host reads) — capture runs on a poll,
/// and unchanged polls must not churn the DB/file every two seconds.
fn store_host_cookies(db: &Db, host: &str, header: &str) -> bool {
    {
        let mut map = store().write().unwrap();
        if header.trim().is_empty() {
            if map.remove(host).is_none() {
                return false;
            }
        } else if map.get(host).map(|v| v.as_str()) == Some(header) {
            return false;
        } else {
            map.insert(host.to_string(), header.to_string());
        }
    }
    db.set_setting(&format!("{COOKIE_KEY_PREFIX}{host}"), header);
    true
}

fn write_ln_cookies_file() {
    let map = store().read().unwrap();
    let body = serde_json::to_string(&*map).unwrap_or_else(|_| "{}".into());
    let file = crate::db::data_dir().join("webview-cookies.json");
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = file.with_extension("json.part");
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, &file);
    }
}

// ---------- small helpers ----------

pub fn host_of(url: &str) -> Option<String> {
    let rest = url.split("://").nth(1)?;
    let host = rest.split('/').next()?.split(':').next()?.trim().trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        None
    } else {
        Some(host.to_lowercase())
    }
}

fn slug(s: &str) -> String {
    let mut out: String = s
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    let out = out.trim_matches('-').to_string();
    out.chars().take(64).collect::<String>().trim_end_matches('-').to_string()
}

fn profile_dir_for_host(host: &str) -> std::path::PathBuf {
    crate::db::data_dir().join("webview-profiles").join(slug(host))
}

fn normalize_site_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let with_scheme = if raw.contains("://") { raw.to_string() } else { format!("https://{raw}") };
    let u = Url::parse(&with_scheme).ok()?;
    match u.scheme() {
        "http" | "https" => Some(u.to_string()),
        _ => None,
    }
}

// ---------- window registry ----------

#[derive(Clone)]
struct WinInfo {
    #[allow(dead_code)]
    source_id: String,
    site_url: String,
    /// Creation generation: a window's cookie-poll thread stops when the
    /// registry entry is replaced by a newer window under the same label.
    generation: u64,
}

fn next_generation() -> u64 {
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::Relaxed)
}

/// Serializes cookie reads: the delayed load-finish capture, the poll
/// thread and the close-time capture can all fire for one window, and
/// concurrent reads on the same WebView2 cookie manager are not safe.
fn capture_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

fn registry() -> &'static Mutex<HashMap<String, WinInfo>> {
    static R: OnceLock<Mutex<HashMap<String, WinInfo>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

fn label_for_source(source_id: &str) -> String {
    format!("{LABEL_PREFIX}{}", slug(source_id))
}

fn label_for_host(host: &str) -> String {
    format!("{LABEL_PREFIX}h-{}", slug(host))
}

/// The URL a source's WebView should open: a user-saved site (asked for
/// once when nothing else is known), else the live source's probed site
/// (Suwayomi/Aniyomi), else a native source's `site_base()` (LN plugins,
/// MangaDex).
pub fn site_url_for(state: &AppState, source_id: &str) -> Option<String> {
    let db = state.db();
    if let Some(saved) = db.setting(&format!("{SITE_KEY_PREFIX}{source_id}")) {
        if let Some(u) = normalize_site_url(&saved) {
            return Some(u);
        }
    }
    drop(db);
    if let Some(info) = state.source_info(source_id) {
        if let Some(u) = normalize_site_url(&info.site_url) {
            return Some(u);
        }
    }
    if source_id == "mangadex" {
        return Some("https://mangadex.org/".into());
    }
    let src = crate::state::make_source(source_id, &state.base(), &state.ln_srv);
    src.and_then(|s| normalize_site_url(&s.site_base()))
}

pub fn save_site_url(db: &Db, source_id: &str, url: &str) -> Option<String> {
    let u = normalize_site_url(url)?;
    db.set_setting(&format!("{SITE_KEY_PREFIX}{source_id}"), &u);
    Some(u)
}

fn open_or_focus(app: &AppHandle, label: &str, source_id: &str, url: &str, title: &str) -> Result<WebviewWindow, String> {
    if let Some(win) = app.get_webview_window(label) {
        let _ = win.show();
        let _ = win.set_focus();
        // Navigate only when the target differs (re-clicking the row's
        // WebView button while logged in shouldn't bounce the page).
        let cur = win.url().map(|u| u.to_string()).unwrap_or_default();
        if cur != url {
            if let Ok(u) = Url::parse(url) {
                let _ = win.navigate(u);
            }
        }
        return Ok(win);
    }
    // A window for the same host may already be open under another
    // label (manual open vs. the LN bridge): reuse it instead of
    // building a second WebView on the same profile directory.
    if let Some(want_host) = host_of(url) {
        let existing = {
            let reg = registry().lock().unwrap();
            reg.iter()
                .find(|(_, info)| host_of(&info.site_url).as_deref() == Some(want_host.as_str()))
                .map(|(l, _)| l.clone())
        };
        if let Some(other) = existing {
            if let Some(win) = app.get_webview_window(&other) {
                let _ = win.show();
                let _ = win.set_focus();
                let cur = win.url().map(|u| u.to_string()).unwrap_or_default();
                if cur != url {
                    if let Ok(u) = Url::parse(url) {
                        let _ = win.navigate(u);
                    }
                }
                return Ok(win);
            }
        }
    }
    let host = host_of(url).unwrap_or_default();
    let parsed = Url::parse(url).map_err(|e| e.to_string())?;
    let app2 = app.clone();
    let label2 = label.to_string();
    let win = WebviewWindowBuilder::new(app, label, WebviewUrl::External(parsed))
        .title(title)
        .inner_size(1100.0, 800.0)
        .min_inner_size(420.0, 320.0)
        .user_agent(CHROME_UA)
        .data_directory(profile_dir_for_host(&host))
        .on_page_load(move |_window, payload| {
            // Keep the shared cookie store fresh as the user browses /
            // logs in. The short delay lets the browser flush the cookie
            // it just set (a solved Cloudflare check sets `cf_clearance`
            // on the response that triggers this load) before we read
            // the store. Never dropped: a fast solve must not be lost to
            // throttling.
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished) {
                let app3 = app2.clone();
                let label3 = label2.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(400));
                    capture(&app3, &label3);
                });
            }
        })
        .build()
        .map_err(|e| e.to_string())?;
    let generation = next_generation();
    registry().lock().unwrap().insert(
        label.to_string(),
        WinInfo { source_id: source_id.to_string(), site_url: url.to_string(), generation },
    );
    spawn_cookie_poll(app.clone(), label.to_string(), generation);
    Ok(win)
}

/// Opens (or focuses) the WebView window for a source id.
pub fn open_for_source(app: &AppHandle, source_id: &str, url: &str, name: &str) -> Result<WebviewWindow, String> {
    let label = label_for_source(source_id);
    // Refresh the shared cookies from a window that stayed open.
    if app.get_webview_window(&label).is_some() {
        std::thread::spawn({
            let app = app.clone();
            let label = label.clone();
            move || {
                capture(&app, &label);
            }
        });
    }
    open_or_focus(app, &label, source_id, url, &format!("{} — WebView", if name.is_empty() { source_id } else { name }))
}

/// Opens (or focuses) the WebView window for a bare host (the LN bridge).
fn open_for_host(app: &AppHandle, url: &str) -> Result<WebviewWindow, String> {
    let host = host_of(url).ok_or_else(|| format!("bad url: {url}"))?;
    let label = label_for_host(&host);
    open_or_focus(app, &label, &format!("web:{host}"), url, &format!("{host} — WebView"))
}

/// Polls one window's cookies until it closes (or a newer window takes
/// its label). Page-load captures alone miss cookies set without a
/// top-level navigation — a clicked Cloudflare/Turnstile checkbox, or
/// an in-page login, can set `cf_clearance`/session cookies while the
/// page stays put — and a capture attempted while the window is being
/// destroyed (the close path) races the teardown. Polling bounds the
/// loss to one interval either way.
fn spawn_cookie_poll(app: AppHandle, label: String, generation: u64) {
    std::thread::spawn(move || loop {
        let alive = {
            let reg = registry().lock().unwrap();
            reg.get(&label).map(|i| i.generation) == Some(generation)
        } && app.get_webview_window(&label).is_some();
        if !alive {
            return;
        }
        capture(&app, &label);
        std::thread::sleep(Duration::from_secs(2));
    });
}

/// Reads the window's cookies and persists them per cookie domain
/// (falling back to the site host). Returns how many cookies were
/// stored. Must run off the main thread (WebView2 cookie reads deadlock
/// on it — Tauri docs).
///
/// Reads the whole profile store (`cookies()`), not just the cookies
/// for the current URL: after a Cloudflare solve the current page may
/// be the interstitial, an external redirect, or `about:blank`, while
/// the `cf_clearance` the user just earned sits under the site's
/// domain — a current-URL read at the wrong moment misses it entirely.
pub fn capture(app: &AppHandle, label: &str) -> usize {
    let _guard = capture_lock().lock().unwrap();
    let Some(win) = app.get_webview_window(label) else { return 0 };
    let (site_url, _source_id) = {
        let reg = registry().lock().unwrap();
        match reg.get(label) {
            Some(info) => (info.site_url.clone(), info.source_id.clone()),
            None => return 0,
        }
    };
    let mut cookies = win.cookies().unwrap_or_default();
    if cookies.is_empty() {
        // Fall back to the current URL's cookies (some backends expose
        // the full store only this way).
        let target = win.url().map(|u| u.to_string()).ok();
        let target = target.as_deref().filter(|u| u.starts_with("http")).unwrap_or(&site_url);
        if let Ok(u) = Url::parse(target) {
            if let Ok(c) = win.cookies_for_url(u) {
                cookies = c;
            }
        }
    }
    if cookies.is_empty() {
        return 0;
    }
    let site_host = host_of(&site_url).unwrap_or_default();
    // Dedupe by (domain, name): the full store can hold the same name
    // at several paths, and a Cookie header wants each name once.
    let mut by_domain: HashMap<String, Vec<String>> = HashMap::new();
    let mut seen: Vec<(String, String)> = Vec::new();
    for c in &cookies {
        let domain = c
            .domain()
            .map(|d| d.trim_start_matches('.').to_lowercase())
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| site_host.clone());
        if domain.is_empty() {
            continue;
        }
        let key = (domain.clone(), c.name().to_string());
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        by_domain.entry(domain).or_default().push(format!("{}={}", c.name(), c.value()));
    }
    let count: usize = by_domain.values().map(|v| v.len()).sum();
    if count == 0 {
        return 0;
    }
    let db = {
        // Fresh connection: capture runs on assorted threads that may
        // not hold the state Db mutex (page-load spawns, bridge).
        match Db::open_existing() {
            Ok(db) => db,
            Err(_) => return 0,
        }
    };
    let mut changed = false;
    for (domain, pairs) in by_domain {
        changed |= store_host_cookies(&db, &domain, &pairs.join("; "));
    }
    if changed {
        write_ln_cookies_file();
    }
    count
}

/// CloseRequested hook (from lib.rs): capture while the window is still
/// alive, on a fresh thread.
pub fn on_close_requested(app: &AppHandle, label: &str) {
    if !label.starts_with(LABEL_PREFIX) {
        return;
    }
    let app = app.clone();
    let label = label.to_string();
    std::thread::spawn(move || {
        capture(&app, &label);
    });
}

// ---------- fetchViaWebview bridge (for the LN host) ----------

fn eval_to_string(win: &WebviewWindow, js: &str) -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    win.eval_with_callback(js.to_string(), move |r| {
        let _ = tx.send(r);
    })
    .ok()?;
    let raw = rx.recv_timeout(Duration::from_secs(15)).ok()?;
    // The callback gets the JS result JSON-serialized; our snippets
    // evaluate to strings, so unquote when that succeeds.
    match serde_json::from_str::<String>(&raw) {
        Ok(s) => Some(s),
        Err(_) => Some(raw),
    }
}

fn is_challenge_probe(probe: &str) -> bool {
    // Probe JSON: {"ready":"...","title":"...","head":"<html...>"}.
    let Ok(v) = serde_json::from_str::<Value>(probe) else { return true };
    let ready = v["ready"].as_str().unwrap_or("");
    let title = v["title"].as_str().unwrap_or("").to_lowercase();
    let head = v["head"].as_str().unwrap_or("").to_lowercase();
    if ready != "complete" {
        return true;
    }
    title.contains("just a moment")
        || title.contains("checking your browser")
        || head.contains("challenges.cloudflare.com")
        || head.contains("attention required! | cloudflare")
        || head.contains("please enable cookies")
}

fn bridge_fetch(app: &AppHandle, url: &str) -> Result<Value, String> {
    let _parsed = Url::parse(url).map_err(|e| format!("bad url: {e}"))?;
    let win = open_for_host(app, url)?;
    // If the window was already somewhere else, `open_or_focus`
    // navigated; give the fresh page a moment to start loading.
    let deadline = Instant::now() + Duration::from_secs(80);
    let mut stable = 0u32;
    loop {
        if Instant::now() >= deadline {
            return Err("the page is still showing a browser check after 80 seconds — solve it in the WebView window (checkbox / challenge) and retry".into());
        }
        std::thread::sleep(Duration::from_millis(1500));
        let probe_js = "(()=>{try{return JSON.stringify({ready:document.readyState,title:document.title,head:(document.documentElement?document.documentElement.outerHTML.slice(0,3000):'')})}catch(e){return JSON.stringify({ready:'',title:'',head:''})}})()";
        let Some(probe) = eval_to_string(&win, probe_js) else {
            stable = 0;
            continue;
        };
        if is_challenge_probe(&probe) {
            stable = 0;
            continue;
        }
        // Ready and not a challenge: one more agreeing poll, so a
        // mid-navigation page doesn't get captured half-rendered.
        stable += 1;
        if stable < 2 {
            continue;
        }
        break;
    }
    let html_js = "(()=>{try{return document.documentElement.outerHTML.slice(0,6000000)}catch(e){return ''}})()";
    let html = eval_to_string(&win, html_js).unwrap_or_default();
    if html.is_empty() {
        return Err("the WebView returned no page content".into());
    }
    // Refresh the shared cookie store from this now-solved session.
    let label = win.label().to_string();
    let _ = capture(app, &label);
    let final_url = win.url().map(|u| u.to_string()).unwrap_or_else(|_| url.to_string());
    let cookies = cookies_for_url(&final_url).unwrap_or_default();
    Ok(json!({ "html": html, "finalUrl": final_url, "cookies": cookies }))
}

impl AppState {
    /// Loopback bridge the LN host calls for `fetchViaWebview`. Ephemeral
    /// port, bearer-authed with the LN host token; the address is handed
    /// to the host via `webview-bridge.json` in the data dir (read at
    /// spawn time by `lnserver::spawn_host`). One fetch at a time.
    pub fn spawn_webview_bridge(self: &Arc<Self>) {
        let st = self.clone();
        std::thread::spawn(move || {
            let listener = match std::net::TcpListener::bind("127.0.0.1:0") {
                Ok(l) => l,
                Err(_) => return,
            };
            let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
            if port == 0 {
                return;
            }
            let url = format!("http://127.0.0.1:{port}");
            let file = crate::db::data_dir().join("webview-bridge.json");
            if let Some(parent) = file.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&file, json!({ "url": url }).to_string());
            let fetch_lock = Arc::new(Mutex::new(()));
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let st2 = st.clone();
                let lock2 = fetch_lock.clone();
                std::thread::spawn(move || handle_bridge(&mut s, &st2, &lock2));
            }
        });
    }
}

fn handle_bridge(s: &mut std::net::TcpStream, state: &Arc<AppState>, fetch_lock: &Arc<Mutex<()>>) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
    // Read headers first, then the Content-Length body.
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        match s.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = find_subsequence(&buf, b"\r\n\r\n") {
                    break pos + 4;
                }
                if buf.len() > 64 * 1024 {
                    return respond(s, 413, &json!({ "error": "too large" }));
                }
            }
            Err(_) => return,
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.lines();
    let first = lines.next().unwrap_or_default();
    if !first.starts_with("POST /webview-fetch") {
        return respond(s, 404, &json!({ "error": "not found" }));
    }
    let want_len: usize = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse().ok())
        .unwrap_or(0);
    let auth_ok = {
        let token = state.ln_srv.token();
        token.is_empty()
            || head.lines().any(|l| {
                l.trim().to_lowercase().starts_with("authorization:")
                    && l.splitn(2, ':').nth(1).map(|v| v.trim()) == Some(format!("Bearer {token}").as_str())
            })
    };
    if !auth_ok {
        return respond(s, 401, &json!({ "error": "bad token" }));
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < want_len && want_len <= 1024 * 1024 {
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&chunk[..n.min(want_len - body.len())]),
            Err(_) => break,
        }
    }
    let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let Some(url) = req["url"].as_str().filter(|u| !u.trim().is_empty()) else {
        return respond(s, 400, &json!({ "error": "missing url" }));
    };
    let url = url.to_string();
    let _guard = fetch_lock.lock().unwrap();
    match bridge_fetch(&state.app, &url) {
        Ok(v) => respond(s, 200, &v),
        Err(e) => respond(s, 200, &json!({ "error": { "code": "WebViewUnavailable", "message": e } })),
    }
}

fn find_subsequence(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn respond(s: &mut std::net::TcpStream, code: u16, obj: &Value) {
    let body = obj.to_string();
    let head = format!(
        "HTTP/1.1 {code} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body.as_bytes());
    let _ = s.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_parsing() {
        assert_eq!(host_of("https://Example.COM:8080/path?q=1").as_deref(), Some("example.com"));
        assert_eq!(host_of("http://sub.example.com/").as_deref(), Some("sub.example.com"));
        assert_eq!(host_of("not a url"), None);
        assert_eq!(host_of(""), None);
    }

    #[test]
    fn site_url_normalization() {
        assert_eq!(normalize_site_url("example.com").as_deref(), Some("https://example.com/"));
        assert_eq!(normalize_site_url(" http://x.io/a ").as_deref(), Some("http://x.io/a"));
        assert_eq!(normalize_site_url("").as_deref(), None);
        assert_eq!(normalize_site_url("file:///etc/passwd").as_deref(), None);
    }

    #[test]
    fn cookie_matching_parent_domains() {
        let mut map = store().write().unwrap();
        map.insert("example.com".into(), "cf=1".into());
        map.insert("sub.example.com".into(), "sess=2".into());
        map.insert("other.org".into(), "x=3".into());
        drop(map);
        // Exact + parent both apply, most specific first.
        assert_eq!(cookies_for_url("https://sub.example.com/a").as_deref(), Some("sess=2; cf=1"));
        // Parent applies to a deeper subdomain; child does NOT apply upward.
        assert_eq!(cookies_for_url("https://deep.example.com/").as_deref(), Some("cf=1"));
        assert_eq!(cookies_for_url("https://example.com/").as_deref(), Some("cf=1"));
        assert_eq!(cookies_for_url("https://unrelated.net/").as_deref(), None);
        assert!(has_cookies_for_host("example.com"));
        let mut map = store().write().unwrap();
        map.retain(|k, _| k == "example.com");
    }

    #[test]
    fn challenge_probe_detection() {
        assert!(is_challenge_probe(r#"{"ready":"complete","title":"Just a moment...","head":"<html>…challenges.cloudflare.com…"}"#));
        assert!(is_challenge_probe(r#"{"ready":"loading","title":"Real title","head":"<html>real</html>"}"#));
        assert!(!is_challenge_probe(r#"{"ready":"complete","title":"Chapter 1","head":"<html>story</html>"}"#));
        assert!(is_challenge_probe("not json"));
    }

    #[test]
    fn slugs_are_label_safe() {
        assert_eq!(slug("tachidesk:12345"), "tachidesk-12345");
        assert_eq!(slug("lnreader:AllNovelFull"), "lnreader-allnovelfull");
        assert_eq!(label_for_source("anime:xy"), "srcwebview-anime-xy");
    }
}
