use crate::source::{ChapterEntry, MangaEntry};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;
use std::path::PathBuf;

/// Which optional columns the opened schema actually has, detected ONCE
/// at construction. The `has_*_column()` helpers used to re-run
/// `PRAGMA table_info` (prepare + collect every column name) on every
/// call — `manga()`/`chapters()` alone did 2–3 per call, and they sit on
/// per-row library/sync/playback-tick paths.
#[derive(Clone, Copy)]
struct ColumnFlags {
    hidden: bool,
    related: bool,
    season: bool,
    lib_order: bool,
    first_seen: bool,
    progress: bool,
    filler: bool,
    category: bool,
    category_hidden: bool,
    sources_ext_pkg: bool,
}

fn detect_columns(c: &Connection) -> ColumnFlags {
    let cols = |table: &str| -> Vec<String> {
        c.prepare(&format!("PRAGMA table_info({table})"))
            .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(1)).map(|it| it.filter_map(|r| r.ok()).collect::<Vec<_>>()))
            .unwrap_or_default()
    };
    let manga = cols("manga");
    let chapter = cols("chapter");
    let category = cols("category");
    let sources = cols("sources");
    let has = |list: &[String], n: &str| list.iter().any(|x| x == n);
    ColumnFlags {
        hidden: has(&manga, "hidden"),
        related: has(&manga, "related"),
        season: has(&manga, "season_number"),
        lib_order: has(&manga, "lib_order"),
        first_seen: has(&chapter, "first_seen"),
        progress: has(&chapter, "progress_secs"),
        filler: has(&chapter, "filler"),
        category: has(&manga, "category_id"),
        category_hidden: has(&category, "hidden"),
        sources_ext_pkg: has(&sources, "ext_pkg"),
    }
}

pub struct Db(pub(crate) Connection, std::sync::OnceLock<ColumnFlags>);

impl Db {
    /// Column-presence flags, detected lazily on first use (not at
    /// construction: `Db::open` builds the struct before its migrations,
    /// and minimal test schemas create their tables afterwards).
    fn flags(&self) -> &ColumnFlags {
        self.1.get_or_init(|| detect_columns(&self.0))
    }
}

impl Db {
    #[cfg(test)]
    pub fn open_in_memory_for_test() -> Self {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE manga(id INTEGER PRIMARY KEY, source TEXT NOT NULL, key TEXT NOT NULL, title TEXT NOT NULL, cover TEXT, description TEXT DEFAULT '', author TEXT DEFAULT '', artist TEXT DEFAULT '', genres TEXT DEFAULT '', status TEXT DEFAULT '', favorite INTEGER DEFAULT 0, added_at INTEGER DEFAULT 0, category_id INTEGER DEFAULT 0, auto_download INTEGER DEFAULT 1, hidden INTEGER DEFAULT 0, lib_order INTEGER DEFAULT 0, season_number REAL DEFAULT -1, UNIQUE(source,key));
             CREATE TABLE chapter(id INTEGER PRIMARY KEY, manga_id INTEGER NOT NULL REFERENCES manga(id) ON DELETE CASCADE, key TEXT NOT NULL, name TEXT NOT NULL, number REAL DEFAULT -1, scanlator TEXT DEFAULT '', date INTEGER DEFAULT 0, ord INTEGER DEFAULT 0, read INTEGER DEFAULT 0, last_page INTEGER DEFAULT 0, read_at INTEGER DEFAULT 0, bookmark INTEGER DEFAULT 0, first_seen INTEGER DEFAULT 0, progress_secs INTEGER DEFAULT 0, duration_secs INTEGER DEFAULT 0, filler INTEGER DEFAULT 0, preview_url TEXT DEFAULT '', UNIQUE(manga_id,key));
             CREATE TABLE category(id INTEGER PRIMARY KEY, name TEXT NOT NULL COLLATE NOCASE, sort_order INTEGER DEFAULT 0, hidden INTEGER DEFAULT 0, UNIQUE(name, hidden));
             CREATE TABLE settings(k TEXT PRIMARY KEY, v TEXT);
             CREATE TABLE IF NOT EXISTS hidden_sources(source TEXT PRIMARY KEY, ext_pkg TEXT DEFAULT '');
             CREATE TABLE IF NOT EXISTS hidden_extensions(pkg TEXT NOT NULL, kind TEXT NOT NULL, PRIMARY KEY(pkg, kind));
             CREATE TABLE manga_reader(manga_id INTEGER PRIMARY KEY REFERENCES manga(id) ON DELETE CASCADE, mode TEXT NOT NULL, rtl INTEGER NOT NULL, dual INTEGER NOT NULL);
             CREATE TABLE novel_reader(manga_id INTEGER PRIMARY KEY REFERENCES manga(id) ON DELETE CASCADE, font_size INTEGER DEFAULT 0, line_height REAL DEFAULT 0, width INTEGER DEFAULT 0);
             CREATE TABLE manga_audio_pref(manga_id INTEGER PRIMARY KEY REFERENCES manga(id) ON DELETE CASCADE, pref TEXT NOT NULL);
             CREATE TABLE manga_quality_pref(manga_id INTEGER PRIMARY KEY REFERENCES manga(id) ON DELETE CASCADE, pref TEXT NOT NULL);
             CREATE TABLE sources(id TEXT PRIMARY KEY, name TEXT NOT NULL, lang TEXT NOT NULL, ext_pkg TEXT DEFAULT '');
             CREATE TABLE tracker_link(manga_id INTEGER NOT NULL REFERENCES manga(id) ON DELETE CASCADE, service TEXT NOT NULL, remote_id TEXT NOT NULL, remote_title TEXT DEFAULT '', PRIMARY KEY(manga_id, service));
             CREATE TABLE IF NOT EXISTS user_stores(url TEXT PRIMARY KEY, added_at INTEGER DEFAULT 0);
             CREATE TABLE IF NOT EXISTS ln_repositories(url TEXT PRIMARY KEY, enabled INTEGER DEFAULT 1, added_at INTEGER DEFAULT 0);
             CREATE TABLE IF NOT EXISTS ln_repo_cache(url TEXT PRIMARY KEY, json TEXT, fetched_at INTEGER DEFAULT 0);
             CREATE TABLE IF NOT EXISTS ln_plugins(id TEXT PRIMARY KEY, name TEXT, site TEXT, lang TEXT, version TEXT, url TEXT, icon_url TEXT, custom_js TEXT, custom_css TEXT, repo_url TEXT, installed_at INTEGER DEFAULT 0);
              CREATE TABLE IF NOT EXISTS anime_repositories(url TEXT PRIMARY KEY, enabled INTEGER DEFAULT 1, added_at INTEGER DEFAULT 0);
              CREATE TABLE IF NOT EXISTS anime_repo_cache(url TEXT PRIMARY KEY, json TEXT, fetched_at INTEGER DEFAULT 0);
              CREATE TABLE IF NOT EXISTS anime_extensions(pkg TEXT PRIMARY KEY, name TEXT, lang TEXT, version TEXT, code INTEGER DEFAULT 0, apk TEXT, nsfw INTEGER DEFAULT 0, repo_url TEXT, sources_json TEXT, installed_at INTEGER DEFAULT 0);
             CREATE TABLE IF NOT EXISTS sync_ts(kind TEXT NOT NULL, entity TEXT NOT NULL, field TEXT NOT NULL, ts INTEGER NOT NULL, PRIMARY KEY(kind,entity,field));
             CREATE TABLE IF NOT EXISTS recents_dismissed(manga_id INTEGER NOT NULL, item_when INTEGER NOT NULL, PRIMARY KEY(manga_id, item_when));
             CREATE TABLE IF NOT EXISTS sync_tombs(kind TEXT NOT NULL, entity TEXT NOT NULL, ts INTEGER NOT NULL, PRIMARY KEY(kind,entity));",
        )
        .unwrap();
        Self(c, std::sync::OnceLock::new())
    }

    /// Opens the app's database (used by background workers that can't use the UI connection).
    pub fn open_existing() -> Result<Self> {
        let c = Connection::open(data_dir().join("library.db"))?;
        // Without a busy timeout the second connection blocks indefinitely
        // when the app's own connection holds a write transaction — this
        // made "Import downloaded" hang forever (spinner, no completion).
        let _ = c.busy_timeout(std::time::Duration::from_secs(10));
        Ok(Self(c, std::sync::OnceLock::new()))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Manga {
    pub id: i64,
    pub source: String,
    pub key: String,
    pub title: String,
    pub cover: Option<String>,
    pub description: String,
    pub author: String,
    pub artist: String,
    pub genres: String,
    pub status: String,
    pub favorite: bool,
    pub hidden: bool,
    /// Stored ", "-joined related-series titles; "" = none known. Kept tolerant
    /// (missing column reads as "") so minimal test schemas keep working.
    pub related: String,
}

#[derive(Clone, Debug)]
pub struct LibManga {
    pub id: i64,
    pub title: String,
    pub cover: Option<String>,
    pub author: String,
    pub artist: String,
    pub genres: String,
    pub unread: i64,
    pub total: i64,
    pub last_read: i64,
    pub added: i64,
    /// Newest chapter upload/fetch activity we know for this series.
    pub latest_chapter: i64,
    /// Max(first_seen) across chapters; 0 when no chapter row has been stamped.
    pub date_fetched: i64,
    /// Manual (drag & drop) library position; 0 = never placed manually.
    pub lib_order: i64,
    /// Series kind derived from the source-id prefix (manga|novel|anime).
    pub kind: String,
    /// Source id (for kind derivation in DTOs that lack a manga row).
    pub source: String,
    /// Hidden-section flag (library() selects it tolerantly).
    pub hidden: bool,
}

#[derive(Clone, Debug)]
pub struct Chapter {
    pub id: i64,
    pub key: String,
    pub name: String,
    pub scanlator: String,
    pub date: i64,
    pub read: bool,
    pub last_page: i64,
    pub bookmark: bool,
    /// Watched position in seconds (anime episodes); 0 = unknown.
    pub progress_secs: i64,
    /// Episode runtime in seconds; 0 = unknown.
    pub duration_secs: i64,
    /// Aniyomi `SEpisode.fillermark`; false for manga/novel rows.
    pub filler: bool,
    /// Aniyomi `SEpisode.preview_url`; "" = none.
    pub preview_url: String,
}

#[derive(Clone, Debug, Default)]
pub struct LibStats {
    pub series: i64,
    pub chapters_read: i64,
    pub chapters_total: i64,
    pub bookmarks: i64,
    pub unread: i64,
    pub downloaded_chapters: i64,
    pub categories: i64,
    pub trackers_linked: i64,
}

/// One row on the Recents page: a series with a new chapters / a recently added
/// series / a series to continue. `kind` says which section it belongs to.
#[derive(Clone, Debug)]
pub struct RecentRow {
    pub manga_id: i64,
    pub title: String,
    pub cover: Option<String>,
    pub kind: String, // "new" | "added" | "continue"
    pub label: String,
    pub when: i64,
}

#[derive(Clone, Debug)]
pub struct HistoryRow {
    pub manga_id: i64,
    pub title: String,
    pub cover: Option<String>,
    pub chapter: String,
    pub read_at: i64,
}

/// Salted PIN digest for the Hidden section (FNV-1a over salt+pin, iterated).
/// Deliberately dependency-free; the stored form also carries a per-PIN salt.
fn pin_digest(salt: &str, pin: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for _ in 0..4096 {
        for b in salt.bytes().chain(pin.bytes()).chain([0u8]) {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Identity used to tell "the same series" apart from a different edition: source + title,
/// normalised the way downloaded folders are matched (sanitised, then case-folded). Suwayomi
/// assigns a fresh internal manga id whenever a series is fetched without being cached, so
/// `(source, key)` alone is NOT a stable identity — the same series reappears under a new key.
pub fn canonical_key(source: &str, title: &str) -> (String, String) {
    (source.trim().to_lowercase(), crate::downloads::valid_filename(title.trim()).to_lowercase())
}

/// A library category (user shelf): every favourite belongs to exactly one
/// (`manga.category_id`, 0 = the built-in "Default comics" shelf) — Tachiyomi semantics.
#[derive(Clone, Debug, PartialEq)]
pub struct Category {
    pub id: i64,
    pub name: String,
    pub sort_order: i64,
    /// Partition: false = main app shelf, true = Hidden-section shelf.
    /// The two partitions have fully separate shelf lists (same names allowed).
    pub hidden: bool,
}

/// The numeric part of a chapter name ("Ch. 12.5" -> 12.5), or -1 when the name
/// carries no number. Chapter rows don't store the parsed number, so it's
/// recovered from the name (first digit run). Used by migration matching and
/// by the series-page chapter search.
pub fn chapter_number_from_name(name: &str) -> f64 {
    // No lowercasing pass needed: digit/dot detection is case-independent
    // (this runs per chapter row on every series-page DTO build).
    let mut num = String::new();
    let mut seen_digit = false;
    let mut seen_dot = false;
    for ch in name.chars() {
        if ch.is_ascii_digit() {
            seen_digit = true;
            if num.len() < 12 { num.push(ch); }
        } else if seen_digit && ch == '.' && !seen_dot {
            seen_dot = true;
            if num.len() < 12 { num.push(ch); }
        } else if seen_digit {
            break;
        }
    }
    if !seen_digit { return -1.0; }
    num.parse::<f64>().unwrap_or(-1.0)
}

/// Chapter-number matching key for migration: the numeric part of a chapter row's
/// identity ("Ch. 12.5" -> 1250 tenths). Rows without a parseable number fall back
/// to name matching instead (i64::MIN sentinel never matches).
fn chap_number_key(c: &Chapter) -> i64 {
    let v = chapter_number_from_name(&c.name);
    if v >= 0.0 { (v * 10.0).round() as i64 } else { i64::MIN }
}

fn norm_cmp_key(s: &str) -> String {
    // Single pass (was trim+to_lowercase+split_whitespace-collect+join:
    // several allocations per call, and identity matching calls this per
    // comparison in O(n^2) loops — see save_chapters/heal_duplicate_chapters).
    let mut out = String::with_capacity(s.len());
    for w in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.extend(w.chars().flat_map(|c| c.to_lowercase()));
    }
    out
}

/// True when two chapter rows describe the same chapter: same scanlator
/// (or one side blank) and either the same normalised name, or the same
/// positive number with one name prefixing the other (short vs full-titled
/// listings of the same chapter). Different scanlators stay distinct.
/// Same-chapter test over PRE-normalised (name, scanlator) keys: hot loops
/// normalise each chapter ONCE (O(n) allocations) instead of 4x per
/// comparison in their O(n^2) pairwise scans.
fn chapter_identity_match_norm(
    an: &str, ascan: &str, a_num: f64,
    bn: &str, bscan: &str, b_num: f64,
) -> bool {
    let scan_eq = ascan == bscan;
    let scan_compat = scan_eq || ascan.is_empty() || bscan.is_empty();
    if an == bn && scan_compat {
        return true;
    }
    if a_num > 0.0 && b_num > 0.0 && (a_num - b_num).abs() < f64::EPSILON && scan_eq {
        let (short, long) = if an.len() <= bn.len() { (an, bn) } else { (bn, an) };
        if !short.is_empty() && long.starts_with(short) {
            return true;
        }
    }
    false
}

pub fn normalize_category_name(s: &str) -> Result<String> {
    let name = s.trim().trim_matches(|c| c == '.' || c == ' ').to_string();
    if name.is_empty() {
        return Err(anyhow::anyhow!("category name must not be empty"));
    }
    if name.len() > 120 {
        return Err(anyhow::anyhow!("category name is too long"));
    }
    Ok(name)
}

/// The app's data folder (`<os data>/TachiPi`): library.db, covers, managed Suwayomi, logs.
pub fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| ".".into()).join("TachiPi")
}

impl Db {
    pub fn open() -> Result<Self> {
        let dir = data_dir();
        std::fs::create_dir_all(&dir)?;
        let c = Connection::open(dir.join("library.db"))?;
        let _ = c.busy_timeout(std::time::Duration::from_secs(10));
        c.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS manga(
               id INTEGER PRIMARY KEY, source TEXT NOT NULL, key TEXT NOT NULL,
               title TEXT NOT NULL, cover TEXT, description TEXT DEFAULT '', author TEXT DEFAULT '',
               artist TEXT DEFAULT '', genres TEXT DEFAULT '', status TEXT DEFAULT '',
               favorite INTEGER DEFAULT 0, added_at INTEGER DEFAULT 0, UNIQUE(source,key));
             CREATE TABLE IF NOT EXISTS chapter(
               id INTEGER PRIMARY KEY, manga_id INTEGER NOT NULL REFERENCES manga(id) ON DELETE CASCADE,
               key TEXT NOT NULL, name TEXT NOT NULL, number REAL DEFAULT -1, scanlator TEXT DEFAULT '',
               date INTEGER DEFAULT 0, ord INTEGER DEFAULT 0, read INTEGER DEFAULT 0,
               last_page INTEGER DEFAULT 0, read_at INTEGER DEFAULT 0, UNIQUE(manga_id,key));
             CREATE TABLE IF NOT EXISTS settings(k TEXT PRIMARY KEY, v TEXT);
             CREATE TABLE IF NOT EXISTS manga_reader(
               manga_id INTEGER PRIMARY KEY REFERENCES manga(id) ON DELETE CASCADE,
               mode TEXT NOT NULL, rtl INTEGER NOT NULL, dual INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS sources(id TEXT PRIMARY KEY, name TEXT NOT NULL, lang TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS tracker_link(
               manga_id INTEGER NOT NULL REFERENCES manga(id) ON DELETE CASCADE,
               service TEXT NOT NULL, remote_id TEXT NOT NULL, remote_title TEXT DEFAULT '',
               PRIMARY KEY(manga_id, service));
             CREATE TABLE IF NOT EXISTS category(
               id INTEGER PRIMARY KEY, name TEXT NOT NULL COLLATE NOCASE, sort_order INTEGER DEFAULT 0, hidden INTEGER DEFAULT 0);
             CREATE TABLE IF NOT EXISTS hidden_sources(source TEXT PRIMARY KEY, ext_pkg TEXT DEFAULT '');
             CREATE TABLE IF NOT EXISTS hidden_extensions(pkg TEXT NOT NULL, kind TEXT NOT NULL, PRIMARY KEY(pkg, kind));
             CREATE TABLE IF NOT EXISTS user_stores(url TEXT PRIMARY KEY, added_at INTEGER DEFAULT 0);
             CREATE TABLE IF NOT EXISTS sync_ts(kind TEXT NOT NULL, entity TEXT NOT NULL, field TEXT NOT NULL, ts INTEGER NOT NULL, PRIMARY KEY(kind,entity,field));
             CREATE TABLE IF NOT EXISTS recents_dismissed(manga_id INTEGER NOT NULL, item_when INTEGER NOT NULL, PRIMARY KEY(manga_id, item_when));
             CREATE TABLE IF NOT EXISTS sync_tombs(kind TEXT NOT NULL, entity TEXT NOT NULL, ts INTEGER NOT NULL, PRIMARY KEY(kind,entity));",
        )?;
        // `CREATE TABLE IF NOT EXISTS` won't add columns to a chapter table created by an
        // older build, so bring existing databases up to date (bookmark is the first).
        let has_bookmark: bool = c
            .prepare("PRAGMA table_info(chapter)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .filter_map(|r| r.ok())
            .any(|n| n == "bookmark");
        if !has_bookmark {
            c.execute("ALTER TABLE chapter ADD COLUMN bookmark INTEGER DEFAULT 0", [])?;
        }
        // library categories: manga.category_id (0 = "Default comics", the built-in shelf)
        let has_category_id: bool = c
            .prepare("PRAGMA table_info(manga)")
            .and_then(|mut s| {
                s.query_map([], |r| r.get::<_, String>(1)).map(|it| it.filter_map(|r| r.ok()).collect::<Vec<_>>())
            })
            .map(|names| names.iter().any(|n| n == "category_id"))
            .unwrap_or(false);
        if !has_category_id {
            c.execute("ALTER TABLE manga ADD COLUMN category_id INTEGER DEFAULT 0", [])?;
        }
        let has_auto_download: bool = c
            .prepare("PRAGMA table_info(manga)")
            .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(1)).map(|it| it.filter_map(|r| r.ok()).collect::<Vec<_>>()))
            .map(|names| names.iter().any(|n| n == "auto_download"))
            .unwrap_or(false);
        if !has_auto_download {
            c.execute("ALTER TABLE manga ADD COLUMN auto_download INTEGER DEFAULT 1", [])?;
        }
        // Auto-download flipped from per-series opt-in to opt-out: every series
        // is included unless the user excluded it. Rows written by older builds
        // stored 0 for "never opted in", so convert them once to excluded (2)
        // to preserve their previous behaviour; rows the user explicitly opted
        // in (1) stay included. New rows default to included (see upsert_manga
        // and the table DEFAULT 1 above).
        {
            let done: bool = c
                .query_row("SELECT 1 FROM settings WHERE k='auto_download_optout_migrated_v1'", [], |_| Ok(()))
                .optional()
                .is_ok_and(|o| o.is_some());
            if !done {
                let _ = c.execute("UPDATE manga SET auto_download=2 WHERE auto_download=0", []);
                let _ = c.execute(
                    "INSERT INTO settings(k,v) VALUES('auto_download_optout_migrated_v1','1') ON CONFLICT(k) DO UPDATE SET v='1'",
                    [],
                );
            }
        }
        // chapters.first_seen: when this build first saw the chapter row (0 = unknown,
        // e.g. backfilled old rows). Auto-download only queues chapters whose first_seen
        // is newer than the last library update, so enabling it never dumps the backlog.
        let has_first_seen: bool = c
            .prepare("PRAGMA table_info(chapter)")
            .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(1)).map(|it| it.filter_map(|r| r.ok()).collect::<Vec<_>>()))
            .map(|names| names.iter().any(|n| n == "first_seen"))
            .unwrap_or(false);
        if !has_first_seen {
            c.execute("ALTER TABLE chapter ADD COLUMN first_seen INTEGER DEFAULT 0", [])?;
        }
        // hidden series (the locked Hidden section): flag only — folders/paths unchanged
        let has_hidden: bool = c
            .prepare("PRAGMA table_info(manga)")
            .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(1)).map(|it| it.filter_map(|r| r.ok()).collect::<Vec<_>>()))
            .map(|names| names.iter().any(|n| n == "hidden"))
            .unwrap_or(false);
        if !has_hidden {
            c.execute("ALTER TABLE manga ADD COLUMN hidden INTEGER DEFAULT 0", [])?;
        }
        // Manual (drag & drop) library order: 0 = unordered (seeds after placed series)
        let has_lib_order: bool = c
            .prepare("PRAGMA table_info(manga)")
            .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(1)).map(|it| it.filter_map(|r| r.ok()).collect::<Vec<_>>()))
            .map(|names| names.iter().any(|n| n == "lib_order"))
            .unwrap_or(false);
        if !has_lib_order {
            c.execute("ALTER TABLE manga ADD COLUMN lib_order INTEGER DEFAULT 0", [])?;
        }
        // Related-series titles (", "-joined): filled by details fetches.
        let has_related: bool = c
            .prepare("PRAGMA table_info(manga)")
            .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(1)).map(|it| it.filter_map(|r| r.ok()).collect::<Vec<_>>()))
            .map(|names| names.iter().any(|n| n == "related"))
            .unwrap_or(false);
        if !has_related {
            c.execute("ALTER TABLE manga ADD COLUMN related TEXT DEFAULT ''", [])?;
        }
        // anime episode progress (seconds watched + runtime) + Aniyomi episode
        // metadata (filler mark, preview thumbnail, season number), additive
        for (table, col, ddl) in [
            ("chapter", "progress_secs", "ALTER TABLE chapter ADD COLUMN progress_secs INTEGER DEFAULT 0"),
            ("chapter", "duration_secs", "ALTER TABLE chapter ADD COLUMN duration_secs INTEGER DEFAULT 0"),
            ("chapter", "filler", "ALTER TABLE chapter ADD COLUMN filler INTEGER DEFAULT 0"),
            ("chapter", "preview_url", "ALTER TABLE chapter ADD COLUMN preview_url TEXT DEFAULT ''"),
            ("manga", "season_number", "ALTER TABLE manga ADD COLUMN season_number REAL DEFAULT -1"),
        ] {
            let has: bool = c
                .prepare(&format!("PRAGMA table_info({table})"))
                .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(1)).map(|it| it.filter_map(|r| r.ok()).collect::<Vec<_>>()))
                .map(|names| names.iter().any(|n| n == col))
                .unwrap_or(false);
            if !has {
                c.execute(ddl, [])?;
            }
        }
        // light-novel plugin repositories / installs / listing cache + per-series
        // novel-reader overrides (font size, line height, measure)
        c.execute_batch(
            "CREATE TABLE IF NOT EXISTS ln_repositories(
               url TEXT PRIMARY KEY, enabled INTEGER DEFAULT 1, added_at INTEGER DEFAULT 0);
             CREATE TABLE IF NOT EXISTS ln_repo_cache(
               url TEXT PRIMARY KEY, json TEXT, fetched_at INTEGER DEFAULT 0);
             CREATE TABLE IF NOT EXISTS ln_plugins(
               id TEXT PRIMARY KEY, name TEXT, site TEXT, lang TEXT, version TEXT,
               url TEXT, icon_url TEXT, custom_js TEXT, custom_css TEXT,
               repo_url TEXT, installed_at INTEGER DEFAULT 0);
             CREATE TABLE IF NOT EXISTS novel_reader(
               manga_id INTEGER PRIMARY KEY REFERENCES manga(id) ON DELETE CASCADE,
               font_size INTEGER DEFAULT 0, line_height REAL DEFAULT 0, width INTEGER DEFAULT 0);
             CREATE TABLE IF NOT EXISTS manga_audio_pref(
               manga_id INTEGER PRIMARY KEY REFERENCES manga(id) ON DELETE CASCADE,
               pref TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS manga_quality_pref(
               manga_id INTEGER PRIMARY KEY REFERENCES manga(id) ON DELETE CASCADE,
               pref TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS anime_repositories(
               url TEXT PRIMARY KEY, enabled INTEGER DEFAULT 1, added_at INTEGER DEFAULT 0);
             CREATE TABLE IF NOT EXISTS anime_repo_cache(
               url TEXT PRIMARY KEY, json TEXT, fetched_at INTEGER DEFAULT 0);
             CREATE TABLE IF NOT EXISTS anime_extensions(
               pkg TEXT PRIMARY KEY, name TEXT, lang TEXT, version TEXT, code INTEGER DEFAULT 0,
               apk TEXT, nsfw INTEGER DEFAULT 0, repo_url TEXT, sources_json TEXT, installed_at INTEGER DEFAULT 0);",
        )?;
        // anime_extensions schema drift: older builds created the table with
        // `sources` (+ `signature`) instead of `sources_json`. Bring existing
        // databases up to the current shape so installs/reads stop failing
        // silently (CREATE TABLE IF NOT EXISTS won't fix an existing table).
        {
            let cols: Vec<String> = c
                .prepare("PRAGMA table_info(anime_extensions)")
                .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(1)).map(|it| it.filter_map(|r| r.ok()).collect::<Vec<_>>()))
                .unwrap_or_default();
            if !cols.is_empty() {
                if cols.iter().any(|n| n == "sources") && !cols.iter().any(|n| n == "sources_json") {
                    let _ = c.execute("ALTER TABLE anime_extensions RENAME COLUMN sources TO sources_json", []);
                }
                if !cols.iter().any(|n| n == "sources_json") {
                    let _ = c.execute("ALTER TABLE anime_extensions ADD COLUMN sources_json TEXT DEFAULT ''", []);
                }
                if !cols.iter().any(|n| n == "signature") {
                    let _ = c.execute("ALTER TABLE anime_extensions ADD COLUMN signature TEXT DEFAULT ''", []);
                }
            }
        }
        // Hidden-partition shelves: category.hidden (0 = main, 1 = Hidden
        // section). The old table had a GLOBAL unique name; rebuild it so a
        // shelf name may exist once per partition. manga.category_id has no
        // FK to category, so the rebuild cannot dangle references; ids and
        // sort orders are preserved verbatim.
        {
            let has_cat_hidden: bool = c
                .prepare("PRAGMA table_info(category)")
                .and_then(|mut s| {
                    s.query_map([], |r| r.get::<_, String>(1)).map(|it| it.filter_map(|r| r.ok()).collect::<Vec<_>>())
                })
                .map(|names| names.iter().any(|n| n == "hidden"))
                .unwrap_or(false);
            if !has_cat_hidden {
                let _ = c.execute_batch(
                    "CREATE TABLE category_new(id INTEGER PRIMARY KEY, name TEXT NOT NULL COLLATE NOCASE, sort_order INTEGER DEFAULT 0, hidden INTEGER DEFAULT 0);
                     INSERT INTO category_new(id,name,sort_order) SELECT id,name,sort_order FROM category;
                     DROP TABLE category;
                     ALTER TABLE category_new RENAME TO category;",
                );
            }
            let _ = c.execute("CREATE UNIQUE INDEX IF NOT EXISTS idx_category_name_partition ON category(name COLLATE NOCASE, hidden)", []);
            // sources.ext_pkg: owning extension package per source id (the
            // sources table used to keep only id/name/lang). Persists the
            // Hidden-partition bookkeeping for "move source to Hidden".
            let has_ext_pkg: bool = c
                .prepare("PRAGMA table_info(sources)")
                .and_then(|mut s| {
                    s.query_map([], |r| r.get::<_, String>(1)).map(|it| it.filter_map(|r| r.ok()).collect::<Vec<_>>())
                })
                .map(|names| names.iter().any(|n| n == "ext_pkg"))
                .unwrap_or(false);
            if !has_ext_pkg {
                let _ = c.execute("ALTER TABLE sources ADD COLUMN ext_pkg TEXT DEFAULT ''", []);
            }
        }
        let db = Self(c, std::sync::OnceLock::new());
        // Secondary indexes for the recents/stats/history scans (only the
        // UNIQUE auto-indexes existed). Cheap no-ops once created.
        let _ = db.0.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_chapter_manga_first_seen ON chapter(manga_id, first_seen);
             CREATE INDEX IF NOT EXISTS idx_chapter_manga_read_at ON chapter(manga_id, read_at);
             CREATE INDEX IF NOT EXISTS idx_chapter_read_at ON chapter(read_at);
             CREATE INDEX IF NOT EXISTS idx_manga_favorite_added ON manga(favorite, added_at);",
        );
        // Built-in kind default shelves ("Default comics" is id 0; light
        // novels and anime each get their own). Seeded here (idempotent) and
        // existing novel/anime series still on shelf 0 are moved onto theirs.
        db.ensure_default_kind_shelves();
        // Hidden series created before the partition existed may point at
        // main-partition shelves; re-point them at their Hidden equivalents.
        db.repair_hidden_categories();
        // One-time heals (collapse duplicate series rows, heal legacy anime
        // chapter keys, collapse duplicate chapter rows). They used to run
        // unconditionally at every startup — full-table scans even on a
        // clean DB. The marker is cleared by backup restore (which can
        // reintroduce duplicates), so restored DBs heal on next start.
        if db.setting("heals_done_v1").as_deref() != Some("1") {
            db.dedupe_manga();
            db.heal_legacy_chapter_keys();
            db.heal_duplicate_chapters();
            db.set_setting("heals_done_v1", "1");
        }
        // Legacy anime rows saved oldest-first (before the source sorted
        // episodes newest-first) break every newest-first assumption —
        // resume-episode picks the LAST episode, and mark-previous marks
        // NEWER episodes instead of earlier ones. One-time repair.
        if db.setting("anime_order_repaired_v1").as_deref() != Some("1") {
            db.repair_ascending_anime_order();
            db.set_setting("anime_order_repaired_v1", "1");
        }
        Ok(db)
    }

    pub fn setting(&self, k: &str) -> Option<String> {
        self.0.query_row("SELECT v FROM settings WHERE k=?", [k], |r| r.get(0)).optional().ok().flatten()
    }
    pub fn set_setting(&self, k: &str, v: &str) {
        let _ = self.0.execute("INSERT INTO settings(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v", [k, v]);
    }
    /// All settings whose key starts with `prefix` (per-host WebView
    /// cookies are stored this way).
    pub fn settings_with_prefix(&self, prefix: &str) -> Vec<(String, String)> {
        let Ok(mut st) = self.0.prepare("SELECT k, v FROM settings WHERE k LIKE ?1 || '%')") else {
            return vec![];
        };
        st.query_map([prefix], |r| Ok((r.get(0)?, r.get(1)?)))
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
    }

    // ---------- user-added extension repositories ----------
    // No repository is added by default: this table only ever holds
    // repositories the user added by hand in Settings, remembered here
    // so they persist across server restarts and server-data resets
    // (the startup reconcile re-adds missing ones to the server).

    pub fn user_stores(&self) -> Vec<String> {
        let Ok(mut st) = self.0.prepare("SELECT url FROM user_stores ORDER BY added_at ASC, url ASC") else {
            return vec![];
        };
        st.query_map([], |r| r.get::<_, String>(0))
            .map(|it| it.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
    }

    /// Is this cover URL one of the library's covers? The image proxy
    /// uses it to keep non-library covers (and reader page images, which
    /// share the proxy) out of the on-disk cover cache.
    pub fn cover_in_library(&self, url: &str) -> bool {
        self.0
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM manga WHERE cover=?1)",
                [url],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| v != 0)
            .unwrap_or(false)
    }

    pub fn library_cover_urls(&self) -> std::collections::HashSet<String> {
        let Ok(mut st) = self
            .0
            .prepare("SELECT cover FROM manga WHERE cover IS NOT NULL AND cover<>''")
        else {
            return std::collections::HashSet::new();
        };
        st.query_map([], |r| r.get::<_, String>(0))
            .map(|it| it.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
    }

    pub fn add_user_store(&self, url: &str) {
        let u = url.trim();
        if !u.is_empty() {
            let _ = self.0.execute(
                "INSERT INTO user_stores(url,added_at) VALUES(?,?) ON CONFLICT(url) DO NOTHING",
                params![u, now()],
            );
        }
    }

    pub fn remove_user_store(&self, url: &str) {
        let _ = self.0.execute("DELETE FROM user_stores WHERE url=?", [url.trim()]);
    }

    /// Remember source names/languages: they decide the download folder name ("Name (LANG)").
    /// Maps a manga row (id,source,key,title,cover,description,author,artist,genres,status,favorite,hidden?).
    /// Column 11 is read tolerantly: minimal test schemas may lack `hidden`.
    fn manga_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Manga> {
        Ok(Manga {
            id: r.get(0)?, source: r.get(1)?, key: r.get(2)?, title: r.get(3)?, cover: r.get(4)?,
            description: r.get(5)?, author: r.get(6)?, artist: r.get(7)?, genres: r.get(8)?,
            status: r.get(9)?, favorite: r.get::<_, i64>(10)? != 0,
            hidden: r.get::<_, i64>(11).unwrap_or(0) != 0,
            related: r.get::<_, String>(12).unwrap_or_default(),
        })
    }

    /// Every known series (library or not), oldest first. Used by the downloads import:
    /// a series can only be matched to its folder by source + title.
    /// Does this database have the `hidden` column? (Real DBs are migrated in
    /// `Db::open`; minimal test schemas may not be.)
    fn has_hidden_column(&self) -> bool {
        self.flags().hidden
    }

    /// Does this database have the `season_number` column? (Same tolerance as above.)
    fn has_season_column(&self) -> bool {
        self.flags().season
    }

    /// Does this database have the `related` column? (Same tolerance as above.)
    fn has_related_column(&self) -> bool {
        self.flags().related
    }

    /// Does this database have the manual-order column? (Same tolerance as above.)
    fn has_lib_order_column(&self) -> bool {
        self.flags().lib_order
    }

    pub fn all_manga(&self) -> Vec<Manga> {
        let hidden_expr = if self.has_hidden_column() { "hidden" } else { "0 AS hidden" };
        let related_expr = if self.has_related_column() { "COALESCE(related,'')" } else { "'' AS related" };
        let season_expr = if self.has_season_column() { "COALESCE(season_number,-1)" } else { "-1 AS season_number" };
        let sql = format!("SELECT id,source,key,title,cover,description,author,artist,genres,status,favorite,{hidden_expr},{related_expr},{season_expr} FROM manga ORDER BY id ASC");
        let mut st = match self.0.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map([], Self::manga_row)
            .map(|it| it.filter_map(|x| x.ok()).collect())
            .unwrap_or_default()
    }

    pub fn save_sources(&self, list: &[crate::source::SourceInfo]) {
        // One transaction (was one autocommit WAL write per source).
        let with_pkg = self.flags().sources_ext_pkg;
        if let Ok(tx) = self.0.unchecked_transaction() {
            for s in list {
                if with_pkg {
                    // Comics sources arrive with ext_pkg="" (the server's
                    // source list carries no package): never overwrite a
                    // learned pkg→source mapping with empty.
                    let _ = tx.execute(
                        "INSERT INTO sources(id,name,lang,ext_pkg) VALUES(?,?,?,?) ON CONFLICT(id) DO UPDATE SET name=excluded.name, lang=excluded.lang, ext_pkg=CASE WHEN excluded.ext_pkg='' THEN sources.ext_pkg ELSE excluded.ext_pkg END",
                        params![s.id, s.name, s.lang, s.ext_pkg],
                    );
                } else {
                    let _ = tx.execute(
                        "INSERT INTO sources(id,name,lang) VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET name=excluded.name, lang=excluded.lang",
                        params![s.id, s.name, s.lang],
                    );
                }
            }
            let _ = tx.commit();
        }
    }

    /// Owning extension package for a saved source id ("" when unknown/absent).
    pub fn source_ext_pkg(&self, id: &str) -> String {
        if id == "mangadex" {
            return String::new();
        }
        if let Some(pid) = id.strip_prefix("lnreader:") {
            return pid.to_string();
        }
        if self.flags().sources_ext_pkg {
            if let Ok(v) = self.0.query_row("SELECT COALESCE(ext_pkg,'') FROM sources WHERE id=?", [id], |r| r.get::<_, String>(0)) {
                if !v.is_empty() {
                    return v;
                }
            }
        }
        String::new()
    }

    // ---------- hidden partition: sources & extensions ----------
    // A source/extension is Hidden-owned when its id (sources) or package
    // (extensions, per kind) is recorded here. Everything not recorded is
    // main-owned. Installs stamp the partition they were installed from;
    // "move source to Hidden" stamps the source id. All helpers tolerate
    // schemas without the tables (minimal test DBs).

    /// Source ids that belong to the Hidden section.
    pub fn hidden_source_ids(&self) -> HashSet<String> {
        let Ok(mut st) = self.0.prepare("SELECT source FROM hidden_sources") else { return HashSet::new() };
        st.query_map([], |r| r.get::<_, String>(0))
            .map(|it| it.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
    }

    /// Record (or clear) one source's Hidden ownership.
    pub fn set_source_partition(&self, source: &str, ext_pkg: &str, hidden: bool) {
        if hidden {
            let _ = self.0.execute(
                "INSERT INTO hidden_sources(source,ext_pkg) VALUES(?,?) ON CONFLICT(source) DO UPDATE SET ext_pkg=excluded.ext_pkg",
                params![source, ext_pkg],
            );
        } else {
            let _ = self.0.execute("DELETE FROM hidden_sources WHERE source=?", [source]);
        }
    }

    /// Extension packages ("comics" | "ln" | "anime") that belong to Hidden.
    pub fn hidden_extension_pkgs(&self, kind: &str) -> HashSet<String> {
        let Ok(mut st) = self.0.prepare("SELECT pkg FROM hidden_extensions WHERE kind=?") else { return HashSet::new() };
        st.query_map([kind], |r| r.get::<_, String>(0))
            .map(|it| it.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
    }

    /// Record (or clear) one extension package's Hidden ownership. Clearing
    /// a package also clears its recorded sources.
    pub fn set_extension_partition(&self, pkg: &str, kind: &str, hidden: bool) {
        if hidden {
            let _ = self.0.execute(
                "INSERT INTO hidden_extensions(pkg,kind) VALUES(?,?) ON CONFLICT(pkg,kind) DO NOTHING",
                params![pkg, kind],
            );
        } else {
            let _ = self.0.execute("DELETE FROM hidden_extensions WHERE pkg=? AND kind=?", params![pkg, kind]);
            let _ = self.0.execute("DELETE FROM hidden_sources WHERE ext_pkg=?", [pkg]);
        }
    }

    /// Package→source-id mappings learned so far (comics: from install
    /// diffs / the server's Extension.sources). Tolerant of older schemas.
    pub fn source_ext_pkgs(&self) -> std::collections::HashMap<String, String> {
        if !self.flags().sources_ext_pkg {
            return std::collections::HashMap::new();
        }
        let Ok(mut st) = self.0.prepare("SELECT id, ext_pkg FROM sources WHERE ext_pkg IS NOT NULL AND ext_pkg<>''") else {
            return std::collections::HashMap::new();
        };
        st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map(|it| it.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
    }

    /// Persists one learned source→package mapping.
    pub fn set_source_ext_pkg(&self, source: &str, ext_pkg: &str) {
        if !self.flags().sources_ext_pkg || ext_pkg.is_empty() {
            return;
        }
        let _ = self.0.execute("UPDATE sources SET ext_pkg=? WHERE id=?", params![ext_pkg, source]);
    }

    /// Sets/clears ONLY the package-level Hidden mark (per-source marks are
    /// managed separately). Used when recomputing a package's mark from its
    /// sources' marks: clearing must not unmark individually moved sources.
    pub fn set_extension_mark_only(&self, pkg: &str, kind: &str, hidden: bool) {
        if hidden {
            let _ = self.0.execute(
                "INSERT INTO hidden_extensions(pkg,kind) VALUES(?,?) ON CONFLICT(pkg,kind) DO NOTHING",
                params![pkg, kind],
            );
        } else {
            let _ = self.0.execute("DELETE FROM hidden_extensions WHERE pkg=? AND kind=?", params![pkg, kind]);
        }
    }

    /// Drops every Hidden mark owned by a package (uninstall cleanup).
    pub fn clear_hidden_marks_for_pkg(&self, pkg: &str, kind: &str) {
        let _ = self.0.execute("DELETE FROM hidden_extensions WHERE pkg=? AND kind=?", params![pkg, kind]);
        let _ = self.0.execute("DELETE FROM hidden_sources WHERE ext_pkg=?", [pkg]);
    }
    pub fn source_info(&self, id: &str) -> Option<(String, String)> {
        self.0.query_row("SELECT name,lang FROM sources WHERE id=?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional().ok().flatten()
    }

    /// Every saved source (id, name, lang). Used to map a downloads source folder
    /// ("Name (LANG)") back to its extension even before sources have (re)loaded.
    pub fn all_sources(&self) -> Vec<(String, String, String)> {
        let mut st = match self.0.prepare("SELECT id,name,lang FROM sources ORDER BY id ASC") {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map(|it| it.filter_map(|x| x.ok()).collect())
            .unwrap_or_default()
    }

    /// Per-series reader overrides: (mode "paged"|"webtoon", right-to-left, two-pages).
    pub fn manga_reader(&self, id: i64) -> Option<(String, bool, bool)> {
        self.0
            .query_row("SELECT mode,rtl,dual FROM manga_reader WHERE manga_id=?", [id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, i64>(2)? != 0))
            })
            .optional()
            .ok()
            .flatten()
    }
    pub fn set_manga_reader(&self, id: i64, mode: &str, rtl: bool, dual: bool) {
        let _ = self.0.execute(
            "INSERT INTO manga_reader(manga_id,mode,rtl,dual) VALUES(?,?,?,?)
             ON CONFLICT(manga_id) DO UPDATE SET mode=excluded.mode, rtl=excluded.rtl, dual=excluded.dual",
            params![id, mode, rtl as i64, dual as i64],
        );
    }
    pub fn clear_manga_reader(&self, id: i64) {
        let _ = self.0.execute("DELETE FROM manga_reader WHERE manga_id=?", [id]);
    }

    /// Canonical identities of every library series (favourites), for marking browse
    /// results that are already in the library. Normalised like `canonical_manga_id`,
    /// so Suwayomi re-keyed series and filename-sanitised titles still match.
    /// Both key sets from ONE lightweight scan (source/title/favorite/hidden
    /// only — `all_manga()` also materializes every description/author/
    /// genres blob just to drop it). Used per browse page and once per
    /// global search instead of 2N full scans.
    pub fn library_and_hidden_keys(&self) -> (HashSet<(String, String)>, HashSet<(String, String)>) {
        let hidden_expr = if self.has_hidden_column() { "COALESCE(hidden,0)" } else { "0" };
        let sql = format!("SELECT source,title,favorite,{hidden_expr} FROM manga");
        let mut lib = HashSet::new();
        let mut hidden = HashSet::new();
        if let Ok(mut st) = self.0.prepare(&sql) {
            if let Ok(rows) = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)? != 0, r.get::<_, i64>(3).unwrap_or(0) != 0))) {
                for row in rows.flatten() {
                    let (source, title, fav, hid) = row;
                    if hid {
                        hidden.insert(canonical_key(&source, &title));
                    } else if fav {
                        lib.insert(canonical_key(&source, &title));
                    }
                }
            }
        }
        (lib, hidden)
    }

    /// Any manga row at all? (Cheaper than `!all_manga().is_empty()`.)
    pub fn has_any_manga(&self) -> bool {
        self.0.query_row("SELECT 1 FROM manga LIMIT 1", [], |_| Ok(())).optional().is_ok_and(|o| o.is_some())
    }

    /// Hide/unhide a series. This flips only the `hidden` flag: the series keeps
    /// its library membership and progress, and nothing on disk (download folders,
    /// filenames) is touched.
    #[allow(dead_code)]
    pub fn set_hidden(&self, manga_id: i64, hidden: bool) {
        let _ = self.0.execute("UPDATE manga SET hidden=? WHERE id=?", params![hidden as i64, manga_id]);
    }

    /// Hidden favourites, like `library()` but for the Hidden section only.
    #[allow(dead_code)] // test/entry-point surface; the UI lists via get_library{hiddenScope}
    pub fn hidden_library(&self) -> Vec<LibManga> {
        self.library().into_iter().filter(|m| m.hidden).collect()
    }

    // ---------- hidden-section PIN ----------

    pub fn has_hidden_pin(&self) -> bool {
        self.setting("hidden_pin").map(|v| !v.trim().is_empty()).unwrap_or(false)
    }

    /// Stores `pin` salted+hashed (never in plain text): `v2:<salt_hex>:<digest>`.
    pub fn set_hidden_pin(&self, pin: &str) {
        let salt = format!("{:x}{:x}", now(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        self.set_setting("hidden_pin", &format!("v2:{salt}:{}", pin_digest(&salt, pin)));
    }

    pub fn clear_hidden_pin(&self) {
        let _ = self.0.execute("DELETE FROM settings WHERE k='hidden_pin'", []);
    }

    pub fn verify_hidden_pin(&self, pin: &str) -> bool {
        let Some(stored) = self.setting("hidden_pin") else { return false };
        let Some(rest) = stored.strip_prefix("v2:") else { return false };
        let Some((salt, digest)) = rest.split_once(':') else { return false };
        pin_digest(salt, pin) == digest
    }

    /// The id of the existing row for this series (same source + normalised title), if any.
    /// Checked before inserting so a series that reappears under a new source key (Suwayomi
    /// behaviour) reuses its row instead of duplicating — chapters and read progress included.
    #[allow(dead_code)]
    pub fn canonical_manga_id(&self, source: &str, title: &str) -> Option<i64> {
        let (src, ttl) = canonical_key(source, title);
        self.all_manga()
            .into_iter()
            .find(|m| canonical_key(&m.source, &m.title) == (src.clone(), ttl.clone()))
            .map(|m| m.id)
    }

    /// Partition-scoped canonical lookup: the same series may exist once in
    /// the main app and once in Hidden (moved series keep their own row), so
    /// inserts must only reuse a row from their own partition.
    pub fn canonical_manga_id_in(&self, source: &str, title: &str, hidden: bool) -> Option<i64> {
        let (src, ttl) = canonical_key(source, title);
        self.all_manga()
            .into_iter()
            .find(|m| m.hidden == hidden && canonical_key(&m.source, &m.title) == (src.clone(), ttl.clone()))
            .map(|m| m.id)
    }

    #[allow(dead_code)]
    pub fn upsert_manga(&self, source: &str, m: &MangaEntry) -> Result<i64> {
        self.upsert_manga_scoped(source, m, false)
    }

    /// Partition-scoped upsert: new rows are born in the caller's partition
    /// (main app vs Hidden section); canonical reuse never crosses partitions.
    pub fn upsert_manga_scoped(&self, source: &str, m: &MangaEntry, hidden: bool) -> Result<i64> {
        // Reuse the canonical row when this series is already known under another key.
        if let Some(id) = self.canonical_manga_id_in(source, &m.title, hidden) {
            let _ = self.0.execute(
                "UPDATE manga SET key=?, title=?, cover=COALESCE(?,cover) WHERE id=?",
                params![m.key, m.title, m.cover, id],
            );
            if m.season_number >= 0.0 && self.has_season_column() {
                let _ = self.0.execute("UPDATE manga SET season_number=? WHERE id=?", params![m.season_number, id]);
            }
            return Ok(id);
        }
        // (source,key) is globally unique: a row with this exact identity in
        // the OTHER partition must never be flipped by an insert here —
        // reuse it untouched (unreachable via the scoped UI, but safe).
        if let Ok(existing) = self.0.query_row("SELECT id FROM manga WHERE source=? AND key=?", params![source, m.key], |r| r.get::<_, i64>(0)) {
            return Ok(existing);
        }
        if hidden && self.has_hidden_column() {
            Ok(self.0.query_row(
                "INSERT INTO manga(source,key,title,cover,hidden) VALUES(?,?,?,?,1)
                 ON CONFLICT(source,key) DO UPDATE SET title=excluded.title, cover=COALESCE(excluded.cover,cover)
                 RETURNING id",
                params![source, m.key, m.title, m.cover],
                |r| r.get(0),
            )?)
        } else {
            Ok(self.0.query_row(
                "INSERT INTO manga(source,key,title,cover) VALUES(?,?,?,?)
                 ON CONFLICT(source,key) DO UPDATE SET title=excluded.title, cover=COALESCE(excluded.cover,cover)
                 RETURNING id",
                params![source, m.key, m.title, m.cover],
                |r| r.get(0),
            )?)
        }
    }

    pub fn update_details(&self, id: i64, m: &MangaEntry) {
        // The key follows the freshest fetch too: a healed (re-resolved) series arrives
        // with a new key, and its cover URL embeds that key.
        let _ = self.0.execute(
            "UPDATE manga SET key=CASE WHEN ?<>'' THEN ? ELSE key END, title=COALESCE(NULLIF(?,''),title), cover=COALESCE(?,cover), description=?, author=?, artist=?, genres=?, status=? WHERE id=?",
            params![m.key, m.key, m.title, m.cover, m.description, m.author, m.artist, m.genres.join(", "), m.status, id],
        );
        // Related titles only overwrite when the fetch actually carried some —
        // listing fetches leave the field empty and must not wipe known data.
        if !m.related.is_empty() && self.has_related_column() {
            let joined = m.related.join(", ");
            let _ = self.0.execute("UPDATE manga SET related=? WHERE id=?", params![joined, id]);
        }
        // Season number (anime): -1 means "not carried by this fetch" for
        // non-anime entries, but a details fetch from an anime host always
        // carries a real season (or -1 for unseasoned). Only overwrite when
        // the value is a real season to avoid wiping on plain existence.
        if m.season_number >= 0.0 && self.has_season_column() {
            let _ = self.0.execute("UPDATE manga SET season_number=? WHERE id=?", params![m.season_number, id]);
        }
    }

    pub fn set_favorite(&self, id: i64, fav: bool) {
        let t = now();
        let _ = self.0.execute(
            "UPDATE manga SET favorite=?, added_at=? WHERE id=?",
            params![fav as i64, if fav { t } else { 0 }, id],
        );
        if let Some(m) = self.manga(id) {
            // Fresh library additions land on their kind's default shelf when
            // they're still on the built-in manga shelf (0): novels → "Default
            // Light Novels", anime → "Default Anime".
            if fav && self.manga_category(id) == 0 {
                if let Some(cat) = self.default_shelf_for_kind_scoped(crate::source::kind_of(&m.source), m.hidden) {
                    self.set_manga_category(id, cat);
                }
            }
            self.sync_set_ts(&crate::syncdoc::canonical_id(&m.source, &m.title), "lib", t);
            if !fav {
                self.sync_add_tomb(&crate::syncdoc::canonical_id(&m.source, &m.title), t);
            }
        }
    }

    pub fn manga(&self, id: i64) -> Option<Manga> {
        let hidden_expr = if self.has_hidden_column() { "hidden" } else { "0 AS hidden" };
        let related_expr = if self.has_related_column() { "COALESCE(related,'')" } else { "'' AS related" };
        let season_expr = if self.has_season_column() { "COALESCE(season_number,-1)" } else { "-1 AS season_number" };
        let sql = format!("SELECT id,source,key,title,cover,description,author,artist,genres,status,favorite,{hidden_expr},{related_expr},{season_expr} FROM manga WHERE id=?");
        self.0
            .query_row(
                &sql,
                [id],
                Self::manga_row,
            )
            .optional()
            .ok()
            .flatten()
    }

    /// Does the chapter table have `first_seen`? (Real DBs are migrated in
    /// `Db::open`; minimal test schemas may not be — same tolerance as `hidden`.)
    fn has_first_seen_column(&self) -> bool {
        self.flags().first_seen
    }

    /// Persists a manual (drag & drop) library order: `ids` in display order.
    /// Positions are 1-based; series not listed keep their previous value.
    pub fn set_library_order(&self, ids: &[i64]) {
        if !self.has_lib_order_column() {
            return;
        }
        if let Ok(tx) = self.0.unchecked_transaction() {
            for (i, id) in ids.iter().enumerate() {
                let _ = tx.execute("UPDATE manga SET lib_order=? WHERE id=?", params![i as i64 + 1, id]);
            }
            let _ = tx.commit();
        }
    }

    pub fn library(&self) -> Vec<LibManga> {
        let fetched_expr = if self.has_first_seen_column() {
            "COALESCE((SELECT MAX(first_seen) FROM chapter c WHERE c.manga_id=m.id),0)"
        } else {
            "0"
        };
        let order_expr = if self.has_lib_order_column() { "COALESCE(m.lib_order,0)" } else { "0" };
        let hidden_expr = if self.has_hidden_column() { "COALESCE(m.hidden,0)" } else { "0" };
        let sql = format!(
            "SELECT m.id,m.title,m.cover,m.added_at,m.author,m.artist,m.genres,
               (SELECT COUNT(*) FROM chapter c WHERE c.manga_id=m.id AND c.read=0),
               (SELECT COUNT(*) FROM chapter c WHERE c.manga_id=m.id),
               COALESCE((SELECT MAX(read_at) FROM chapter c WHERE c.manga_id=m.id),0),
               COALESCE((SELECT MAX(date) FROM chapter c WHERE c.manga_id=m.id),0),
               {fetched_expr},
               {order_expr},
               COALESCE(m.source,''),
               {hidden_expr}
             FROM manga m WHERE m.favorite=1"
        );
        let mut st = match self.0.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        let rows: Vec<LibManga> = st
            .query_map([], |r| {
                let source: String = r.get(13).unwrap_or_default();
                Ok(LibManga { id: r.get(0)?, title: r.get(1)?, cover: r.get(2)?, added: r.get(3)?, author: r.get(4)?, artist: r.get(5)?, genres: r.get(6)?, unread: r.get(7)?, total: r.get(8)?, last_read: r.get(9)?, latest_chapter: r.get(10)?, date_fetched: r.get(11)?, lib_order: r.get(12)?, kind: crate::source::kind_of(&source).to_string(), source, hidden: r.get::<_, i64>(14).unwrap_or(0) != 0 })
            })
            .map(|it| it.filter_map(|x| x.ok()).collect())
            .unwrap_or_default();
        // Safety net: never show the same series twice, even if duplicate rows still exist
        // in the table (dedupe_manga runs at startup; this covers anything created since).
        let mut seen: HashSet<(String, String)> = HashSet::new();
        // Dedupe on the row's own source/title (already selected) — this
        // used to re-fetch each manga row (3 PRAGMAs + a SELECT per row).
        rows.into_iter()
            .filter(|r| seen.insert(canonical_key(&r.source, &r.title)))
            .collect()
    }

    /// Collapses duplicate rows for the same series (same source + normalised title,
    /// different source keys) into one. The survivor is the richest row (favourite,
    /// then most chapters, then most read); chapters, read progress, bookmarks and
    /// reader settings from the merged rows are carried over. Runs at startup.
    pub fn dedupe_manga(&self) {
        use std::collections::HashMap;
        let mut groups: HashMap<(String, String), Vec<Manga>> = HashMap::new();
        for m in self.all_manga() {
            groups.entry(canonical_key(&m.source, &m.title)).or_default().push(m);
        }
        for (_, group) in groups {
            if group.len() < 2 {
                continue;
            }
            // Richest first: favourite, then has a usable cover (its key still resolves —
            // Suwayomi deletes uncached manga rows, stranding the old key/cover URL),
            // then most chapters, then earliest id.
            let usable = |m: &Manga| -> bool {
                match &m.cover {
                    Some(c) if !c.is_empty() => crate::covers::read(c).is_some(),
                    _ => false,
                }
            };
            // Usable-cover + chapter count computed ONCE per row here —
            // the sort comparator used to re-read the cover file from disk
            // on every comparison.
            let mut ranked: Vec<(Manga, i64, bool)> = group
                .into_iter()
                .map(|m| {
                    let n = self
                        .0
                        .query_row("SELECT count(*) FROM chapter WHERE manga_id=?", [m.id], |r| r.get::<_, i64>(0))
                        .unwrap_or(0);
                    let u = usable(&m);
                    (m, n, u)
                })
                .collect();
            ranked.sort_by(|a, b| {
                b.0.favorite
                    .cmp(&a.0.favorite)
                    .then(b.2.cmp(&a.2))
                    .then(b.1.cmp(&a.1))
                    .then(a.0.id.cmp(&b.0.id))
            });
            let group_favourite = ranked.iter().any(|(m, _, _)| m.favorite);
            let (keep, _, keep_usable) = ranked.remove(0);
            // If the survivor's cover is unusable but a merged twin has a usable one,
            // adopt the twin's key + cover (a Suwayomi thumbnail URL embeds the key, so
            // the cover only works with the matching key).
            let mut keep = keep;
            if !keep_usable {
                if let Some((dup, _, _)) = ranked.iter().find(|(_, _, u)| *u) {
                    keep.key = dup.key.clone();
                    keep.cover = dup.cover.clone();
                }
            }
            let Some(tx) = self.0.unchecked_transaction().ok() else { continue };
            for (dup, ..) in &ranked {
                // chapters the survivor already has keep the survivor's progress;
                // the rest move over (plain UPDATE would clash on UNIQUE(manga_id,key)).
                let _ = tx.execute(
                    "UPDATE chapter SET manga_id=? WHERE manga_id=? AND key NOT IN (SELECT key FROM chapter WHERE manga_id=?)",
                    params![keep.id, dup.id, keep.id],
                );
                let _ = tx.execute("DELETE FROM chapter WHERE manga_id=?", [dup.id]);
                // survivor's reader settings win; take the duplicate's only if it has none
                let _ = tx.execute(
                    "INSERT INTO manga_reader(manga_id,mode,rtl,dual) SELECT ?,mode,rtl,dual FROM manga_reader WHERE manga_id=? \
                     ON CONFLICT(manga_id) DO NOTHING",
                    params![keep.id, dup.id],
                );
                let _ = tx.execute("DELETE FROM manga WHERE id=?", [dup.id]);
            }
            // if any merged row was in the library, the survivor is too; give it a sane added_at.
            // Also persist an adopted key/cover from a usable twin (covers embed the key).
            let _ = tx.execute(
                "UPDATE manga SET favorite=?|favorite, added_at=COALESCE(NULLIF(added_at,0),?), key=?, cover=? WHERE id=?",
                params![if group_favourite { 1 } else { 0 }, now(), keep.key, keep.cover, keep.id],
            );
            let _ = tx.commit();
        }
    }

    /// Startup heal for legacy anime chapter keys: older builds keyed
    /// episodes by their URL (opaque base64) while current sources return
    /// the fork's numeric episode id, leaving duplicate row pairs per
    /// episode. Fold each non-numeric row's read/bookmark/last_page into
    /// the numeric row with the same (manga_id, name), then delete the
    /// legacy row. Name-only matching is exact here because both rows
    /// came from the same source listing for the same series. Idempotent.
    pub fn heal_legacy_chapter_keys(&self) {
        // ANIME ROWS ONLY (manga.source LIKE 'anime:%'): manga chapters
        // legitimately carry string keys and must never be merged/deleted.
        // Match twins by episode NUMBER (>0; 0/-1 = unset) — identical
        // across key generations while legacy rows carry full titles so
        // name matching alone misses them — falling back to exact name.
        // Fold group state INTO the numeric-keyed rows…
        let _ = self.0.execute(
            "UPDATE chapter AS c SET
               read=(SELECT MAX(read) FROM chapter c2 WHERE c2.manga_id=c.manga_id
                       AND ((c.number>0 AND c2.number=c.number) OR (c.number<=0 AND c2.name=c.name))),
               bookmark=(SELECT MAX(bookmark) FROM chapter c2 WHERE c2.manga_id=c.manga_id
                       AND ((c.number>0 AND c2.number=c.number) OR (c.number<=0 AND c2.name=c.name))),
               last_page=(SELECT MAX(last_page) FROM chapter c2 WHERE c2.manga_id=c.manga_id
                       AND ((c.number>0 AND c2.number=c.number) OR (c.number<=0 AND c2.name=c.name)))
             WHERE c.key NOT GLOB '*[^0-9]*'
               AND c.manga_id IN (SELECT id FROM manga WHERE source LIKE 'anime:%')
               AND EXISTS (SELECT 1 FROM chapter c3 WHERE c3.manga_id=c.manga_id
                       AND ((c.number>0 AND c3.number=c.number) OR (c.number<=0 AND c3.name=c.name))
                       AND c3.key GLOB '*[^0-9]*')",
            [],
        );
        // …then delete the non-numeric duplicates that have a numeric twin.
        let _ = self.0.execute(
            "DELETE FROM chapter WHERE key GLOB '*[^0-9]*'
               AND manga_id IN (SELECT id FROM manga WHERE source LIKE 'anime:%')
               AND EXISTS (SELECT 1 FROM chapter c3 WHERE c3.manga_id=chapter.manga_id
                       AND ((chapter.number>0 AND c3.number=chapter.number) OR (chapter.number<=0 AND c3.name=chapter.name))
                       AND c3.key NOT GLOB '*[^0-9]*')",
            [],
        );
    }

    /// One-time repair for anime series whose episodes were saved
    /// OLDEST-first (ord ascending with episode number). The whole app
    /// treats the stored list as newest-first (ord ASC): the series
    /// page, resume-episode ("oldest unwatched" = last unread row),
    /// reader next/previous, and mark-previous (everything after the
    /// clicked row). On an ascending-stored series those all invert —
    /// e.g. "mark previous as watched" on Episode 5 marked episodes
    /// 6+ instead. Current sources sort newest-first, so ascending
    /// numbered rows are legacy; flip their ord. ANIME ONLY: manga
    /// ord is the source's own listing order and stays untouched.
    /// Idempotent (after the flip the numbers descend). Mixed or
    /// unnumbered series are left alone.
    pub fn repair_ascending_anime_order(&self) {
        let anime_ids: Vec<i64> = {
            let mut st = match self.0.prepare("SELECT id FROM manga WHERE source LIKE 'anime:%'") {
                Ok(s) => s,
                Err(_) => return,
            };
            let rows = st.query_map([], |r| r.get::<_, i64>(0));
            match rows {
                Ok(it) => it.filter_map(|r| r.ok()).collect(),
                Err(_) => return,
            }
        };
        for manga_id in anime_ids {
            // (id, number, ord) in stored order.
            let rows: Vec<(i64, f64, i64)> = {
                let mut st = match self.0.prepare("SELECT id,number,ord FROM chapter WHERE manga_id=? ORDER BY ord ASC, id ASC") {
                    Ok(s) => s,
                    Err(_) => continue,
                };
                let mapped = st.query_map([manga_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?, r.get::<_, i64>(2)?)));
                let collected = match mapped {
                    Ok(it) => it.filter_map(|r| r.ok()).collect::<Vec<(i64, f64, i64)>>(),
                    Err(_) => continue,
                };
                collected
            };
            let numbered: Vec<f64> = rows.iter().map(|r| r.1).filter(|n| *n > 0.0).collect();
            let ascending = numbered.len() >= 2
                && numbered.first() < numbered.last()
                && numbered.windows(2).all(|w| w[0] <= w[1]);
            if !ascending {
                continue;
            }
            let max_ord = rows.iter().map(|r| r.2).max().unwrap_or(0);
            if let Ok(tx) = self.0.unchecked_transaction() {
                let mut ok = true;
                for (id, _, ord) in &rows {
                    if tx.execute("UPDATE chapter SET ord=? WHERE id=?", params![max_ord - ord, id]).is_err() {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    let _ = tx.commit();
                }
            }
        }
    }

    /// Startup heal for duplicate chapter rows of ANY kind (Todo.md:
    /// "Kagurabachi" duplicates): groups rows of one series by chapter
    /// identity (`chapter_identity_match`) and collapses each group into
    /// one survivor, folding read/bookmark/last_page/progress maxima in.
    /// Survivor choice prefers a row whose key is present in the series'
    /// freshest fetch isn't known here, so: most state (read+bookmark+
    /// progress), then most recent date, then lowest id. Idempotent.
    pub fn heal_duplicate_chapters(&self) {
        use std::collections::HashMap;
        let progress_cols = self.has_episode_progress_columns();
        let (p_expr, _d_expr, _f, _pv) = self.chapter_exprs();
        let sql = format!(
            "SELECT id,manga_id,key,name,scanlator,date,read,last_page,bookmark,number,{p_expr} FROM chapter"
        );
        let rows: Vec<(i64, i64, String, String, String, i64, i64, i64, i64, f64, i64)> = {
            let Ok(mut st) = self.0.prepare(&sql) else { return };
            let Ok(mapped) = st.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, i64>(8)?,
                    r.get::<_, f64>(9)?,
                    r.get::<_, i64>(10).unwrap_or(0),
                ))
            }) else { return };
            mapped.filter_map(|r| r.ok()).collect()
        };
        let mut by_manga: HashMap<i64, Vec<usize>> = HashMap::new();
        for (i, r) in rows.iter().enumerate() {
            by_manga.entry(r.1).or_default().push(i);
        }
        // Normalised identity keys once per row (the pairwise loop below
        // used to re-normalise 4 strings per comparison — startup heal
        // over a large library was O(n^2) allocations).
        let norms: Vec<(String, String)> = rows.iter().map(|r| (norm_cmp_key(&r.3), norm_cmp_key(&r.4))).collect();
        let score = |r: &(i64, i64, String, String, String, i64, i64, i64, i64, f64, i64)| -> (i64, i64, i64) {
            (r.6 + r.8 + if r.10 > 0 { 1 } else { 0 }, r.5, -r.0)
        };
        for (_mid, idxs) in &by_manga {
            if idxs.len() < 2 {
                continue;
            }
            let mut parent: std::collections::HashMap<usize, usize> = idxs.iter().map(|&i| (i, i)).collect();
            fn find(parent: &mut std::collections::HashMap<usize, usize>, mut x: usize) -> usize {
                while parent[&x] != x {
                    let nxt = parent[&x];
                    parent.insert(x, parent[&nxt]);
                    x = nxt;
                }
                x
            }
            for a in 0..idxs.len() {
                for b in (a + 1)..idxs.len() {
                    let (ra, rb) = (&rows[idxs[a]], &rows[idxs[b]]);
                    let (na, nb) = (&norms[idxs[a]], &norms[idxs[b]]);
                    if chapter_identity_match_norm(&na.0, &na.1, ra.9, &nb.0, &nb.1, rb.9) {
                        let (x, y) = (find(&mut parent, idxs[a]), find(&mut parent, idxs[b]));
                        if x != y {
                            parent.insert(x, y);
                        }
                    }
                }
            }
            let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
            for &i in idxs {
                let root = find(&mut parent, i);
                groups.entry(root).or_default().push(i);
            }
            for (_root, members) in groups {
                if members.len() < 2 {
                    continue;
                }
                let surv = *members.iter().max_by_key(|&&i| score(&rows[i])).unwrap_or(&members[0]);
                let surv_id = rows[surv].0;
                let (mut rd, mut bm, mut lp, mut ps) = (0i64, 0i64, 0i64, 0i64);
                for &i in &members {
                    if i == surv {
                        continue;
                    }
                    let r = &rows[i];
                    rd = rd.max(r.6);
                    bm = bm.max(r.8);
                    lp = lp.max(r.7);
                    ps = ps.max(r.10);
                    let _ = self.0.execute("DELETE FROM chapter WHERE id=?", [r.0]);
                }
                let _ = self.0.execute(
                    "UPDATE chapter SET read=MAX(read,?), bookmark=MAX(bookmark,?), last_page=MAX(last_page,?) WHERE id=?",
                    params![rd, bm, lp, surv_id],
                );
                if progress_cols && ps > 0 {
                    let _ = self.0.execute(
                        "UPDATE chapter SET progress_secs=MAX(progress_secs,?) WHERE id=?",
                        params![ps, surv_id],
                    );
                }
            }
        }
    }

    pub fn save_chapters(&self, manga_id: i64, chs: &[ChapterEntry]) -> Result<()> {
        // Real databases get `first_seen` from `Db::open`'s migration; minimal test
        // schemas may not have it — write without the column in that case.
        let stamp_seen = self
            .0
            .prepare("PRAGMA table_info(chapter)")
            .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(1)).map(|it| it.filter_map(|r| r.ok()).collect::<Vec<_>>()))
            .map(|names| names.iter().any(|n| n == "first_seen"))
            .unwrap_or(false);
        let stamp_meta = self.has_episode_meta_columns();
        let progress_cols = self.has_episode_progress_columns();
        let tx = self.0.unchecked_transaction()?;
        let t = now();
        // De-duplicated incoming list (same key or same chapter identity
        // twice in one fetch) plus, for every kind, adoption of an existing
        // row for the same chapter under a different key (re-key in place,
        // preserving read/bookmark/progress) and folding of leftover
        // duplicate rows into it. This is the generalized form of the
        // anime-only legacy re-key below — sources of every kind re-issue
        // chapter keys (e.g. Suwayomi refresh) and a plain upsert by
        // (manga_id,key) strands duplicates (Todo.md: Kagurabachi).
        let mut chs_dedup: Vec<ChapterEntry> = Vec::new();
        // Normalised (name, scanlator) per deduped entry, computed once —
        // this loop is O(n^2) comparisons and used to allocate 4
        // normalised strings per comparison.
        let mut dedup_norms: Vec<(String, String)> = Vec::new();
        for c in chs.iter() {
            let cn = (norm_cmp_key(&c.name), norm_cmp_key(&c.scanlator));
            let dup = chs_dedup.iter().zip(&dedup_norms).any(|(d, dn)| {
                d.key == c.key
                    || chapter_identity_match_norm(&dn.0, &dn.1, d.number, &cn.0, &cn.1, c.number)
            });
            if !dup {
                chs_dedup.push(c.clone());
                dedup_norms.push(cn);
            }
        }
        {
            use std::collections::HashSet as HS2;
            let incoming_keys: HS2<String> = chs_dedup.iter().map(|c| c.key.clone()).collect();
            // Existing rows with their normalised identity keys computed
            // once (the two scans below are O(n) per incoming chapter and
            // used to re-normalise 4 strings per comparison).
            let mut existing: Vec<(i64, String, String, String, f64, (String, String))> = {
                let mut st = tx.prepare("SELECT id,key,name,scanlator,number FROM chapter WHERE manga_id=?").expect("chapter select");
                let rows = st.query_map([manga_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, f64>(4)?))).expect("chapter rows");
                rows.filter_map(|r| r.ok())
                    .map(|(id, key, name, scan, num)| {
                        let n = (norm_cmp_key(&name), norm_cmp_key(&scan));
                        (id, key, name, scan, num, n)
                    })
                    .collect()
            };
            let mut claimed: HS2<i64> = HS2::new();
            for (c, cn) in chs_dedup.iter().zip(&dedup_norms) {
                let surv_idx = existing.iter().position(|r| r.1 == c.key).or_else(|| {
                    existing.iter().position(|r| {
                        !claimed.contains(&r.0)
                            && !incoming_keys.contains(&r.1)
                            && chapter_identity_match_norm(&r.5.0, &r.5.1, r.4, &cn.0, &cn.1, c.number)
                    })
                });
                let Some(si) = surv_idx else { continue };
                let surv_id = existing[si].0;
                if existing[si].1 != c.key {
                    let _ = tx.execute("UPDATE chapter SET key=? WHERE id=?", params![c.key, surv_id]);
                    existing[si].1 = c.key.clone();
                }
                claimed.insert(surv_id);
                let others: Vec<i64> = existing
                    .iter()
                    .filter(|r| {
                        r.0 != surv_id
                            && !claimed.contains(&r.0)
                            && chapter_identity_match_norm(&r.5.0, &r.5.1, r.4, &cn.0, &cn.1, c.number)
                    })
                    .map(|r| r.0)
                    .collect();
                for oid in &others {
                    let _ = tx.execute(
                        "UPDATE chapter SET read=MAX(read,(SELECT read FROM chapter WHERE id=?)), bookmark=MAX(bookmark,(SELECT bookmark FROM chapter WHERE id=?)), last_page=MAX(last_page,(SELECT last_page FROM chapter WHERE id=?)) WHERE id=?",
                        params![oid, oid, oid, surv_id],
                    );
                    if progress_cols {
                        let _ = tx.execute(
                            "UPDATE chapter SET progress_secs=MAX(progress_secs,(SELECT progress_secs FROM chapter WHERE id=?)), duration_secs=MAX(duration_secs,(SELECT duration_secs FROM chapter WHERE id=?)) WHERE id=?",
                            params![oid, oid, surv_id],
                        );
                    }
                    let _ = tx.execute("DELETE FROM chapter WHERE id=?", [oid]);
                }
                if !others.is_empty() {
                    existing.retain(|r| r.0 == surv_id || !others.contains(&r.0));
                }
            }
        }
        // Legacy re-key (ANIME ONLY — manga chapters legitimately carry
        // string keys): older builds stored the episode URL as the chapter
        // key; current sources hand back the server's numeric id. A plain
        // upsert by (manga_id,key) would strand the old rows (read state,
        // bookmarks, downloads) and duplicate every chapter. Adopt an
        // existing row whose key is non-numeric — matched by number, then
        // name — by rewriting its key in place before the upsert below.
        let is_anime = self
            .0
            .query_row("SELECT source FROM manga WHERE id=?", [manga_id], |r| r.get::<_, String>(0))
            .map(|s| s.starts_with("anime:"))
            .unwrap_or(false);
        if is_anime {
            use std::collections::HashSet;
            let existing: HashSet<(String, String)> = {
                let mut st = tx.prepare("SELECT key, name FROM chapter WHERE manga_id=?").expect("chapter select");
                let rows = st.query_map([manga_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).expect("chapter rows");
                rows.filter_map(|r| r.ok()).collect()
            };
            let numeric_keys: HashSet<&str> = existing.iter().map(|(k, _)| k.as_str()).filter(|k| k.trim().parse::<i64>().is_ok()).collect();
            // Legacy rows carry FULL episode titles ("Episode 1: I'm Luffy!…")
            // while current rows use short names ("Episode 1") — name match
            // alone misses them. Episode NUMBER is identical across
            // generations, so match by number first, name as fallback.
            let existing_full: Vec<(String, String, f64)> = {
                let mut st = tx.prepare("SELECT key, name, number FROM chapter WHERE manga_id=?").expect("chapter select");
                let rows = st.query_map([manga_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, f64>(2)?))).expect("chapter rows");
                rows.filter_map(|r| r.ok()).collect()
            };
            for c in chs {
                if c.key.trim().parse::<i64>().is_err() || numeric_keys.contains(c.key.as_str()) {
                    continue;
                }
                // number>0 only: 0/-1 means "unset" (manga rows) and must
                // never act as an identity match.
                let adopt = existing_full
                    .iter()
                    .find(|(k, _, n)| k.trim().parse::<i64>().is_err() && c.number > 0.0 && (*n - c.number).abs() < f64::EPSILON)
                    .or_else(|| existing_full.iter().find(|(k, n, _)| *n == c.name && k.trim().parse::<i64>().is_err()));
                if let Some((old_key, _, _)) = adopt {
                    let _ = tx.execute(
                        "UPDATE chapter SET key=? WHERE manga_id=? AND key=?",
                        params![c.key, manga_id, old_key],
                    );
                }
            }
            // Merge leftovers: a legacy row for the SAME episode (matched by
            // number, falling back to name) folds its read/bookmark into the
            // numeric row, then is deleted so the list shows each episode once.
            for c in chs {
                if c.key.trim().parse::<i64>().is_err() {
                    continue;
                }
                if c.number > 0.0 {
                    let _ = tx.execute(
                        "UPDATE chapter SET
                           read=(SELECT MAX(read) FROM chapter WHERE manga_id=? AND number=?),
                           bookmark=(SELECT MAX(bookmark) FROM chapter WHERE manga_id=? AND number=?)
                         WHERE manga_id=? AND key=?",
                        params![manga_id, c.number, manga_id, c.number, manga_id, c.key],
                    );
                    let _ = tx.execute(
                        "DELETE FROM chapter WHERE manga_id=? AND number=? AND key<>? AND key NOT GLOB '*[^0-9]*'",
                        params![manga_id, c.number, c.key],
                    );
                } else {
                    let _ = tx.execute(
                        "UPDATE chapter SET
                           read=(SELECT MAX(read) FROM chapter WHERE manga_id=? AND name=?),
                           bookmark=(SELECT MAX(bookmark) FROM chapter WHERE manga_id=? AND name=?)
                         WHERE manga_id=? AND key=?",
                        params![manga_id, c.name, manga_id, c.name, manga_id, c.key],
                    );
                    let _ = tx.execute(
                        "DELETE FROM chapter WHERE manga_id=? AND name=? AND key<>? AND key NOT GLOB '*[^0-9]*'",
                        params![manga_id, c.name, c.key],
                    );
                }
            }
        }
        for (i, c) in chs_dedup.iter().enumerate() {
            if stamp_seen && stamp_meta {
                tx.execute(
                    "INSERT INTO chapter(manga_id,key,name,number,scanlator,date,ord,first_seen,filler,preview_url) VALUES(?,?,?,?,?,?,?,?,?,?)
                     ON CONFLICT(manga_id,key) DO UPDATE SET name=excluded.name, number=excluded.number,
                       scanlator=excluded.scanlator, date=excluded.date, ord=excluded.ord,
                       filler=excluded.filler, preview_url=excluded.preview_url",
                    params![manga_id, c.key, c.name, c.number, c.scanlator, c.date, i as i64, t, c.filler as i64, c.preview_url],
                )?;
            } else if stamp_seen {
                tx.execute(
                    "INSERT INTO chapter(manga_id,key,name,number,scanlator,date,ord,first_seen) VALUES(?,?,?,?,?,?,?,?)
                     ON CONFLICT(manga_id,key) DO UPDATE SET name=excluded.name, number=excluded.number,
                       scanlator=excluded.scanlator, date=excluded.date, ord=excluded.ord",
                    params![manga_id, c.key, c.name, c.number, c.scanlator, c.date, i as i64, t],
                )?;
            } else if stamp_meta {
                tx.execute(
                    "INSERT INTO chapter(manga_id,key,name,number,scanlator,date,ord,filler,preview_url) VALUES(?,?,?,?,?,?,?,?,?)
                     ON CONFLICT(manga_id,key) DO UPDATE SET name=excluded.name, number=excluded.number,
                       scanlator=excluded.scanlator, date=excluded.date, ord=excluded.ord,
                       filler=excluded.filler, preview_url=excluded.preview_url",
                    params![manga_id, c.key, c.name, c.number, c.scanlator, c.date, i as i64, c.filler as i64, c.preview_url],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO chapter(manga_id,key,name,number,scanlator,date,ord) VALUES(?,?,?,?,?,?,?)
                     ON CONFLICT(manga_id,key) DO UPDATE SET name=excluded.name, number=excluded.number,
                       scanlator=excluded.scanlator, date=excluded.date, ord=excluded.ord",
                    params![manga_id, c.key, c.name, c.number, c.scanlator, c.date, i as i64],
                )?;
            }
        }
        tx.commit()?;
        // When this series' chapter/episode list was last fetched from the
        // source (see refresh_manga's throttle: the server re-scrapes the
        // full list on every fetchEpisodes call, which for a 1,100-episode
        // series is seconds of extension parsing on every open).
        let _ = self.0.execute(
            "INSERT INTO settings(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
            params![format!("chapters_fetched_at_{manga_id}"), t.to_string()],
        );
        if stamp_seen {
            // Stamp this series' pre-existing rows (0) so only chapters first
            // seen from now on can ever look "new". Scoped to this series:
            // the unscoped sweep full-scanned the whole chapter table on
            // every save (per series during a library update). Other
            // series' 0-rows are harmless (never `> since`) and get stamped
            // when their own chapters next save.
            let _ = self.0.execute("UPDATE chapter SET first_seen=? WHERE manga_id=? AND first_seen=0", params![t, manga_id]);
        }
        Ok(())
    }

    /// Unix seconds when this series' chapters were last fetched from its
    /// source (stamped by `save_chapters`); 0 = never / unknown.
    pub fn chapters_fetched_at(&self, manga_id: i64) -> i64 {
        self.setting(&format!("chapters_fetched_at_{manga_id}"))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    }

    /// Chapter rows first seen after `since` (unix seconds), oldest last-seen first.
    /// Used by auto-download: a chapter counts as *new* only when this build saw it
    /// for the first time after the previous library update ran.
    /// Anime progress columns present? (Real DBs are migrated in `Db::open`;
    /// minimal test schemas may not be — same tolerance as `hidden`.)
    fn has_episode_progress_columns(&self) -> bool {
        self.flags().progress
    }

    /// Aniyomi episode columns (`filler`, `preview_url`) present? Tolerant like above.
    fn has_episode_meta_columns(&self) -> bool {
        self.flags().filler
    }

    fn chapter_exprs(&self) -> (String, String, String, String) {
        let (p, d) = if self.has_episode_progress_columns() {
            ("COALESCE(progress_secs,0)".to_string(), "COALESCE(duration_secs,0)".to_string())
        } else {
            ("0".to_string(), "0".to_string())
        };
        let (f, pv) = if self.has_episode_meta_columns() {
            ("COALESCE(filler,0)".to_string(), "COALESCE(preview_url,'')".to_string())
        } else {
            ("0".to_string(), "''".to_string())
        };
        (p, d, f, pv)
    }

    pub fn new_chapters_since(&self, manga_id: i64, since: i64) -> Vec<Chapter> {
        let (p_expr, d_expr, f_expr, pv_expr) = self.chapter_exprs();
        let sql = format!(
            "SELECT id,key,name,scanlator,date,read,last_page,bookmark,{p_expr},{d_expr},{f_expr},{pv_expr} FROM chapter
             WHERE manga_id=? AND first_seen>? ORDER BY ord ASC"
        );
        let mut st = match self.0.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map(params![manga_id, since], |r| Ok(Chapter {
            id: r.get(0)?,
            key: r.get(1)?,
            name: r.get(2)?,
            scanlator: r.get(3)?,
            date: r.get(4)?,
            read: r.get::<_, i64>(5)? != 0,
            last_page: r.get(6)?,
            bookmark: r.get::<_, i64>(7)? != 0,
            progress_secs: r.get(8).unwrap_or(0),
            duration_secs: r.get(9).unwrap_or(0),
            filler: r.get::<_, i64>(10).unwrap_or(0) != 0,
            preview_url: r.get::<_, String>(11).unwrap_or_default(),
        }))
        .map(|it| it.filter_map(|x| x.ok()).collect())
        .unwrap_or_default()
    }

    pub fn chapters(&self, manga_id: i64) -> Vec<Chapter> {
        let (p_expr, d_expr, f_expr, pv_expr) = self.chapter_exprs();
        let sql = format!("SELECT id,key,name,scanlator,date,read,last_page,bookmark,{p_expr},{d_expr},{f_expr},{pv_expr} FROM chapter WHERE manga_id=? ORDER BY ord ASC");
        let mut st = match self.0.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map([manga_id], |r| {
            Ok(Chapter { id: r.get(0)?, key: r.get(1)?, name: r.get(2)?, scanlator: r.get(3)?, date: r.get(4)?, read: r.get::<_, i64>(5)? != 0, last_page: r.get(6)?, bookmark: r.get::<_, i64>(7)? != 0, progress_secs: r.get(8).unwrap_or(0), duration_secs: r.get(9).unwrap_or(0), filler: r.get::<_, i64>(10).unwrap_or(0) != 0, preview_url: r.get::<_, String>(11).unwrap_or_default() })
        })
        .map(|it| it.filter_map(|x| x.ok()).collect())
        .unwrap_or_default()
    }

    /// One chapter row by id (vs. materializing the series' whole chapter
    /// list just to find it — the common case for opens/plays/downloads).
    pub fn chapter(&self, chapter_id: i64) -> Option<Chapter> {
        let (p_expr, d_expr, f_expr, pv_expr) = self.chapter_exprs();
        let sql = format!("SELECT id,key,name,scanlator,date,read,last_page,bookmark,{p_expr},{d_expr},{f_expr},{pv_expr} FROM chapter WHERE id=?");
        self.0
            .query_row(&sql, [chapter_id], |r| {
                Ok(Chapter { id: r.get(0)?, key: r.get(1)?, name: r.get(2)?, scanlator: r.get(3)?, date: r.get(4)?, read: r.get::<_, i64>(5)? != 0, last_page: r.get(6)?, bookmark: r.get::<_, i64>(7)? != 0, progress_secs: r.get(8).unwrap_or(0), duration_secs: r.get(9).unwrap_or(0), filler: r.get::<_, i64>(10).unwrap_or(0) != 0, preview_url: r.get::<_, String>(11).unwrap_or_default() })
            })
            .optional()
            .ok()
            .flatten()
    }

    /// Stamp runtimes (seconds) for many chapters in one transaction —
    /// the duration-backfill path. Only fills zero durations.
    pub fn stamp_durations(&self, pairs: &[(i64, i64)]) {
        if pairs.is_empty() || !self.has_episode_progress_columns() {
            return;
        }
        if let Ok(tx) = self.0.unchecked_transaction() {
            for (id, secs) in pairs {
                let _ = tx.execute("UPDATE chapter SET duration_secs=? WHERE id=? AND duration_secs=0", params![secs, id]);
            }
            let _ = tx.commit();
        }
    }

    /// Saves watched position for an anime episode (seconds). Marks the
    /// episode read at ≥90% of a known duration, mirroring `set_progress`.
    pub fn set_episode_progress(&self, chapter_id: i64, secs: i64, duration_secs: i64, ended: bool) {
        let t = now();
        // Duration may arrive separately (observer "duration" event passes
        // secs=0) — read-marking must use the known duration, not reject a
        // duration-only update as 0%. Fetch the effective duration first.
        let known_duration = if duration_secs > 0 {
            duration_secs
        } else if self.has_episode_progress_columns() {
            self.0
                .query_row("SELECT duration_secs FROM chapter WHERE id=?", [chapter_id], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
        } else {
            0
        };
        let read = ended || (known_duration > 0 && secs > 0 && secs * 10 >= known_duration * 9);
        if self.has_episode_progress_columns() {
            let _ = self.0.execute(
                "UPDATE chapter SET progress_secs=CASE WHEN ?>0 THEN ? ELSE progress_secs END,
                 duration_secs=CASE WHEN ?>0 THEN ? ELSE duration_secs END,
                 read=CASE WHEN ?=1 THEN 1 ELSE read END, read_at=? WHERE id=?",
                params![secs.max(0), secs.max(0), duration_secs.max(0), duration_secs.max(0), read as i64, t, chapter_id],
            );
        }
        if read {
            self.sync_set_ts(&chapter_id.to_string(), "read", t);
        }
    }

    // ---------- novel reader settings ----------

    /// Per-series novel-reader overrides: (font_size px, line_height, width px); 0 = default.
    pub fn novel_reader(&self, manga_id: i64) -> Option<(i64, f64, i64)> {
        self.0
            .query_row("SELECT font_size,line_height,width FROM novel_reader WHERE manga_id=?", [manga_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?, r.get::<_, i64>(2)?))
            })
            .optional()
            .ok()
            .flatten()
    }

    pub fn set_novel_reader(&self, manga_id: i64, font_size: i64, line_height: f64, width: i64) {
        let _ = self.0.execute(
            "INSERT INTO novel_reader(manga_id,font_size,line_height,width) VALUES(?,?,?,?)
             ON CONFLICT(manga_id) DO UPDATE SET font_size=excluded.font_size, line_height=excluded.line_height, width=excluded.width",
            params![manga_id, font_size, line_height, width],
        );
    }

    // ---------- light-novel repositories / plugins ----------

    pub fn ln_repositories(&self) -> Vec<(String, bool)> {
        let Ok(mut st) = self.0.prepare("SELECT url,enabled FROM ln_repositories ORDER BY added_at ASC, url ASC") else {
            return vec![];
        };
        st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0)))
            .map(|it| it.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
    }

    pub fn add_ln_repository(&self, url: &str) {
        let u = url.trim();
        if !u.is_empty() {
            // Re-adding a known repository turns it back on.
            let _ = self.0.execute(
                "INSERT INTO ln_repositories(url,enabled,added_at) VALUES(?,1,?) ON CONFLICT(url) DO UPDATE SET enabled=1",
                params![u, now()],
            );
        }
    }

    pub fn remove_ln_repository(&self, url: &str) {
        let _ = self.0.execute("DELETE FROM ln_repositories WHERE url=?", [url.trim()]);
    }

    pub fn set_ln_repository_enabled(&self, url: &str, enabled: bool) {
        let _ = self.0.execute("UPDATE ln_repositories SET enabled=? WHERE url=?", params![enabled as i64, url.trim()]);
    }

    pub fn ln_repo_cached(&self, url: &str) -> Option<String> {
        self.0.query_row("SELECT json FROM ln_repo_cache WHERE url=?", [url], |r| r.get(0)).optional().ok().flatten()
    }

    pub fn set_ln_repo_cache(&self, url: &str, json: &str) {
        let _ = self.0.execute(
            "INSERT INTO ln_repo_cache(url,json,fetched_at) VALUES(?,?,?) ON CONFLICT(url) DO UPDATE SET json=excluded.json, fetched_at=excluded.fetched_at",
            params![url, json, now()],
        );
    }

    /// Installed LN plugins: (id, name, site, lang, version, url, icon_url, repo_url).
    pub fn ln_plugins(&self) -> Vec<(String, String, String, String, String, String, String, String)> {
        let Ok(mut st) = self.0.prepare("SELECT id,name,site,lang,version,url,icon_url,repo_url FROM ln_plugins ORDER BY name ASC") else {
            return vec![];
        };
        st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0).unwrap_or_default(),
                r.get::<_, String>(1).unwrap_or_default(),
                r.get::<_, String>(2).unwrap_or_default(),
                r.get::<_, String>(3).unwrap_or_default(),
                r.get::<_, String>(4).unwrap_or_default(),
                r.get::<_, String>(5).unwrap_or_default(),
                r.get::<_, String>(6).unwrap_or_default(),
                r.get::<_, String>(7).unwrap_or_default(),
            ))
        })
        .map(|it| it.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_ln_plugin(&self, id: &str, name: &str, site: &str, lang: &str, version: &str, url: &str, icon_url: &str, custom_js: &str, custom_css: &str, repo_url: &str) {
        let _ = self.0.execute(
            "INSERT INTO ln_plugins(id,name,site,lang,version,url,icon_url,custom_js,custom_css,repo_url,installed_at)
             VALUES(?,?,?,?,?,?,?,?,?,?,?)
             ON CONFLICT(id) DO UPDATE SET name=excluded.name, site=excluded.site, lang=excluded.lang,
               version=excluded.version, url=excluded.url, icon_url=excluded.icon_url,
               custom_js=excluded.custom_js, custom_css=excluded.custom_css, repo_url=excluded.repo_url",
            params![id, name, site, lang, version, url, icon_url, custom_js, custom_css, repo_url, now()],
        );
    }

    pub fn delete_ln_plugin(&self, id: &str) {
        let _ = self.0.execute("DELETE FROM ln_plugins WHERE id=?", [id]);
    }

    // ---------- anime (Aniyomi) repositories / extensions ----------
    // Same shape as the LN tables above, but the index format is Tachiyomi's
    // `index.min.json` (`name/pkg/apk/lang/code/version/nsfw/sources[]`) and
    // installs are APK files downloaded to `<data>/TachiPi/anime-extensions/`.

    pub fn anime_repositories(&self) -> Vec<(String, bool)> {
        let Ok(mut st) = self.0.prepare("SELECT url,enabled FROM anime_repositories ORDER BY added_at ASC, url ASC") else {
            return vec![];
        };
        st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0)))
            .map(|it| it.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
    }

    pub fn add_anime_repository(&self, url: &str) {
        let u = url.trim();
        if !u.is_empty() {
            // Re-adding a known repository turns it back on.
            let _ = self.0.execute(
                "INSERT INTO anime_repositories(url,enabled,added_at) VALUES(?,1,?) ON CONFLICT(url) DO UPDATE SET enabled=1",
                params![u, now()],
            );
        }
    }

    pub fn remove_anime_repository(&self, url: &str) {
        let _ = self.0.execute("DELETE FROM anime_repositories WHERE url=?", [url.trim()]);
    }

    pub fn set_anime_repository_enabled(&self, url: &str, enabled: bool) {
        let _ = self.0.execute("UPDATE anime_repositories SET enabled=? WHERE url=?", params![enabled as i64, url.trim()]);
    }

    pub fn anime_repo_cached(&self, url: &str) -> Option<String> {
        self.0.query_row("SELECT json FROM anime_repo_cache WHERE url=?", [url], |r| r.get(0)).optional().ok().flatten()
    }

    pub fn set_anime_repo_cache(&self, url: &str, json: &str) {
        let _ = self.0.execute(
            "INSERT INTO anime_repo_cache(url,json,fetched_at) VALUES(?,?,?) ON CONFLICT(url) DO UPDATE SET json=excluded.json, fetched_at=excluded.fetched_at",
            params![url, json, now()],
        );
    }

    /// Installed anime extensions: (pkg, name, lang, version, code, apk, nsfw, repo_url, sources_json).
    pub fn anime_extensions(&self) -> Vec<(String, String, String, String, i64, String, bool, String, String)> {
        let Ok(mut st) = self.0.prepare("SELECT pkg,name,lang,version,code,apk,nsfw,repo_url,sources_json FROM anime_extensions ORDER BY name ASC") else {
            return vec![];
        };
        st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0).unwrap_or_default(),
                r.get::<_, String>(1).unwrap_or_default(),
                r.get::<_, String>(2).unwrap_or_default(),
                r.get::<_, String>(3).unwrap_or_default(),
                r.get::<_, i64>(4).unwrap_or(0),
                r.get::<_, String>(5).unwrap_or_default(),
                r.get::<_, i64>(6).unwrap_or(0) != 0,
                r.get::<_, String>(7).unwrap_or_default(),
                r.get::<_, String>(8).unwrap_or_default(),
            ))
        })
        .map(|it| it.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_anime_extension(&self, pkg: &str, name: &str, lang: &str, version: &str, code: i64, apk: &str, nsfw: bool, repo_url: &str, sources_json: &str) -> Result<()> {
        // Propagate failures: the caller must not report "installed" when the
        // row didn't land (that was the phantom-install bug on drifted schemas).
        self.0.execute(
            "INSERT INTO anime_extensions(pkg,name,lang,version,code,apk,nsfw,repo_url,sources_json,installed_at)
             VALUES(?,?,?,?,?,?,?,?,?,?)
             ON CONFLICT(pkg) DO UPDATE SET name=excluded.name, lang=excluded.lang,
               version=excluded.version, code=excluded.code, apk=excluded.apk, nsfw=excluded.nsfw,
               repo_url=excluded.repo_url, sources_json=excluded.sources_json",
            params![pkg, name, lang, version, code, apk, nsfw as i64, repo_url, sources_json, now()],
        )?;
        Ok(())
    }

    pub fn delete_anime_extension(&self, pkg: &str) {
        let _ = self.0.execute("DELETE FROM anime_extensions WHERE pkg=?", [pkg]);
    }

    pub fn set_progress(&self, chapter_id: i64, page: i64, read: bool) {
        let t = now();
        let _ = self.0.execute(
            "UPDATE chapter SET last_page=?, read=CASE WHEN ?=1 THEN 1 ELSE read END, read_at=? WHERE id=?",
            params![page, read as i64, t, chapter_id],
        );
        if read {
            self.sync_set_ts(&chapter_id.to_string(), "read", t);
        }
    }

    pub fn mark_read(&self, chapter_id: i64, read: bool) {
        let t = now();
        let _ = self.0.execute(
            "UPDATE chapter SET read=?, last_page=0, read_at=CASE WHEN ?=1 THEN ? ELSE read_at END WHERE id=?",
            params![read as i64, read as i64, t, chapter_id],
        );
        self.sync_set_ts(&chapter_id.to_string(), "read", t);
    }

    /// Marks many chapters at once. Does not touch read_at, so bulk changes don't flood History.
    pub fn mark_ids(&self, ids: &[i64], read: bool) {
        let t = now();
        if let Ok(tx) = self.0.unchecked_transaction() {
            for id in ids {
                let _ = tx.execute("UPDATE chapter SET read=?, last_page=0 WHERE id=?", params![read as i64, id]);
                let _ = tx.execute(
                    "INSERT INTO sync_ts(kind,entity,field,ts) VALUES('chapter',?,'read',?) ON CONFLICT(kind,entity,field) DO UPDATE SET ts=excluded.ts",
                    params![id.to_string(), t],
                );
            }
            let _ = tx.commit();
        }
    }

    pub fn mark_all(&self, manga_id: i64, read: bool) {
        let ids: Vec<i64> = self.chapters(manga_id).iter().map(|c| c.id).collect();
        self.mark_ids(&ids, read);
    }

    /// Bookmark/unbookmark one chapter. Deliberately independent of read state:
    /// bookmarking a read chapter (or an unread one) is allowed either way.
    pub fn set_bookmark(&self, chapter_id: i64, bookmark: bool) {
        let _ = self.0.execute("UPDATE chapter SET bookmark=? WHERE id=?", params![bookmark as i64, chapter_id]);
        self.sync_set_ts(&chapter_id.to_string(), "bm", now());
    }

    /// Aggregate counts for the Stats page (visible library only — hidden excluded).
    #[allow(dead_code)]
    pub fn stats(&self) -> LibStats {
        self.stats_scoped(false)
    }

    /// Partition-scoped stats: one partition's library only.
    pub fn stats_scoped(&self, hidden: bool) -> LibStats {
        let vis = format!("m.favorite=1 AND COALESCE(m.hidden,0)={}", hidden as i64);
        let q = |sql: &str| -> i64 { self.0.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap_or(0) };
        let cat_expr = if self.flags().category_hidden { format!(" WHERE COALESCE(hidden,0)={}", hidden as i64) } else { String::new() };
        LibStats {
            series: q(&format!("SELECT COUNT(*) FROM manga m WHERE {vis}")),
            chapters_read: q(&format!("SELECT COUNT(*) FROM chapter c JOIN manga m ON m.id=c.manga_id WHERE {vis} AND c.read=1")),
            chapters_total: q(&format!("SELECT COUNT(*) FROM chapter c JOIN manga m ON m.id=c.manga_id WHERE {vis}")),
            bookmarks: q(&format!("SELECT COUNT(*) FROM chapter c JOIN manga m ON m.id=c.manga_id WHERE {vis} AND c.bookmark=1")),
            unread: q(&format!("SELECT COUNT(*) FROM chapter c JOIN manga m ON m.id=c.manga_id WHERE {vis} AND c.read=0")),
            downloaded_chapters: 0, // filled by the app (needs the downloads folder)
            categories: q(&format!("SELECT COUNT(*) FROM category{cat_expr}")),
            trackers_linked: q(&format!("SELECT COUNT(*) FROM tracker_link t JOIN manga m ON m.id=t.manga_id WHERE {vis}")),
        }
    }

    /// Recents rows (main partition): newest chapters first-seen since
    /// `since`, most recently added series, and series with recent reading
    /// progress. Hidden series excluded.
    #[allow(dead_code)]
    pub fn recents(&self, since: i64) -> Vec<RecentRow> {
        self.recents_scoped(since, false)
    }

    /// Partition-scoped recents: exactly one partition's rows (main or Hidden).
    pub fn recents_scoped(&self, since: i64, hidden: bool) -> Vec<RecentRow> {
        let h = hidden as i64;
        let mut out: Vec<RecentRow> = vec![];
        // Only the "new chapters" query binds `since`; the others take no params
        // (rusqlite rejects extra bindings, so bind per-query).
        let push = |sql: &str, kind: &str, binds_since: bool, out: &mut Vec<RecentRow>| {
            if let Ok(mut st) = self.0.prepare(sql) {
                let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<RecentRow> {
                    Ok(RecentRow { manga_id: r.get(0)?, title: r.get(1)?, cover: r.get(2)?, kind: kind.to_string(), label: r.get(3)?, when: r.get(4)? })
                };
                if binds_since {
                    if let Ok(rows) = st.query_map(params![since], map) {
                        out.extend(rows.filter_map(|r| r.ok()));
                    }
                } else if let Ok(rows) = st.query_map([], map) {
                    out.extend(rows.filter_map(|r| r.ok()));
                }
            }
        };
        push(&format!("SELECT m.id,m.title,m.cover,c.name,c.first_seen FROM chapter c JOIN manga m ON m.id=c.manga_id
              WHERE m.favorite=1 AND COALESCE(m.hidden,0)={h} AND c.first_seen>? AND c.read=0
              ORDER BY c.first_seen DESC LIMIT 50"), "new", true, &mut out);
        push(&format!("SELECT id,title,cover,('Added ' || date(added_at,'unixepoch')) ,added_at FROM manga
              WHERE favorite=1 AND COALESCE(hidden,0)={h} AND added_at>0 ORDER BY added_at DESC LIMIT 50"), "added", false, &mut out);
        push(&format!("SELECT m.id,m.title,m.cover,c.name,c.read_at FROM chapter c JOIN manga m ON m.id=c.manga_id
              WHERE m.favorite=1 AND COALESCE(m.hidden,0)={h} AND c.read_at>0
              AND c.id=(SELECT id FROM chapter c2 WHERE c2.manga_id=m.id ORDER BY c2.read_at DESC LIMIT 1)
              ORDER BY c.read_at DESC LIMIT 50"), "continue", false, &mut out);
        out.sort_by(|a, b| b.when.cmp(&a.when));
        // Entries the user dismissed from Recents stay gone until the
        // series has newer activity (a later `when` is a different row).
        let dismissed = self.dismissed_recents();
        if !dismissed.is_empty() {
            out.retain(|r| !dismissed.contains(&(r.manga_id, r.when)));
        }
        out
    }

    /// User-dismissed Recents entries, keyed by the entry's own timestamp:
    /// dismissing hides that exact entry; a newer event for the same
    /// series (new chapter/read after `item_when`) shows again.
    pub fn dismiss_recent(&self, manga_id: i64, item_when: i64) {
        let _ = self.0.execute("INSERT OR IGNORE INTO recents_dismissed(manga_id,item_when) VALUES(?,?)", params![manga_id, item_when]);
    }

    fn dismissed_recents(&self) -> HashSet<(i64, i64)> {
        let Ok(mut st) = self.0.prepare("SELECT manga_id,item_when FROM recents_dismissed") else { return HashSet::new() };
        st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
            .map(|it| it.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
    }

    #[allow(dead_code)]
    pub fn history(&self) -> Vec<HistoryRow> {
        self.history_scoped(false)
    }

    /// Partition-scoped history (recently read series of one partition).
    pub fn history_scoped(&self, hidden: bool) -> Vec<HistoryRow> {
        let sql = format!(
            "SELECT m.id,m.title,m.cover,c.name,c.read_at FROM chapter c JOIN manga m ON m.id=c.manga_id
             WHERE c.read_at>0 AND COALESCE(m.hidden,0)={} AND c.id=(SELECT id FROM chapter c2 WHERE c2.manga_id=m.id ORDER BY c2.read_at DESC LIMIT 1)
             ORDER BY c.read_at DESC LIMIT 100",
            hidden as i64
        );
        let mut st = match self.0.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        let mut rows: Vec<HistoryRow> = st
            .query_map([], |r| Ok(HistoryRow { manga_id: r.get(0)?, title: r.get(1)?, cover: r.get(2)?, chapter: r.get(3)?, read_at: r.get(4)? }))
            .map(|it| it.filter_map(|x| x.ok()).collect())
            .unwrap_or_default();
        // Same dismissals as Recents (a dismissed read event stays gone
        // from both until the series is read again).
        let dismissed = self.dismissed_recents();
        if !dismissed.is_empty() {
            rows.retain(|r| !dismissed.contains(&(r.manga_id, r.read_at)));
        }
        rows
    }

    // ---------- categories ----------
    /// Built-in default shelf names per kind. Manga's default is the virtual
    /// shelf 0 ("Default comics"); novels/anime get real category rows so
    /// they can be filtered, renamed… no — built-ins are protected from
    /// deletion/rename below, like shelf 0.
    pub fn default_shelf_name_for_kind(kind: &str) -> &'static str {
        match kind {
            "novel" => "Default Light Novels",
            "anime" => "Default Anime",
            _ => "Default comics",
        }
    }

    /// The category id of a kind's built-in default shelf (0 for manga).
    /// Ensures the row exists; returns 0 when the category table is absent
    /// (minimal test schemas). Main partition.
    #[allow(dead_code)]
    pub fn default_shelf_for_kind(&self, kind: &str) -> Option<i64> {
        self.default_shelf_for_kind_scoped(kind, false)
    }

    /// Partition-scoped variant: Hidden has its OWN "Default Light Novels" /
    /// "Default Anime" rows, separate from the main app's.
    pub fn default_shelf_for_kind_scoped(&self, kind: &str, hidden: bool) -> Option<i64> {
        if kind != "novel" && kind != "anime" {
            return Some(0);
        }
        if hidden && !self.flags().category_hidden {
            return None;
        }
        let name = Self::default_shelf_name_for_kind(kind);
        let sql = if self.flags().category_hidden {
            "SELECT id FROM category WHERE name=? COLLATE NOCASE AND COALESCE(hidden,0)=?"
        } else {
            "SELECT id FROM category WHERE name=? COLLATE NOCASE"
        };
        let mut st = self.0.prepare(sql).ok()?;
        let rows: Vec<i64> = if self.flags().category_hidden {
            st.query_map(params![name, hidden as i64], |r| r.get::<_, i64>(0)).ok()?.filter_map(|r| r.ok()).collect()
        } else {
            st.query_map([name], |r| r.get::<_, i64>(0)).ok()?.filter_map(|r| r.ok()).collect()
        };
        rows.into_iter().next()
    }

    /// Ids of the built-in kind shelves in BOTH partitions (protected from
    /// deletion/rename).
    fn builtin_shelf_ids(&self) -> Vec<i64> {
        let mut out = vec![];
        for hidden in [false, true] {
            for k in ["novel", "anime"] {
                if let Some(id) = self.default_shelf_for_kind_scoped(k, hidden) {
                    if id != 0 && !out.contains(&id) {
                        out.push(id);
                    }
                }
            }
        }
        out
    }

    /// Seeds the built-in novel/anime default shelves and moves any existing
    /// novel/anime series still on shelf 0 onto theirs (one-time backfill on
    /// open; later additions are handled by `set_favorite`). Best effort —
    /// minimal test schemas without the category table are skipped.
    pub fn ensure_default_kind_shelves(&self) {
        let with_hidden = self.flags().category_hidden;
        for hidden in [false, true] {
            for kind in ["novel", "anime"] {
                let name = Self::default_shelf_name_for_kind(kind);
                let next = if with_hidden {
                    self.0
                        .query_row("SELECT COALESCE(MAX(sort_order), -1) + 1 FROM category WHERE COALESCE(hidden,0)=?", [hidden as i64], |r| r.get::<_, i64>(0))
                        .unwrap_or(0)
                } else {
                    self.0
                        .query_row("SELECT COALESCE(MAX(sort_order), -1) + 1 FROM category", [], |r| r.get::<_, i64>(0))
                        .unwrap_or(0)
                };
                if with_hidden {
                    let _ = self.0.execute(
                        "INSERT INTO category(name, sort_order, hidden) VALUES(?,?,?) ON CONFLICT(name, hidden) DO NOTHING",
                        params![name, next, hidden as i64],
                    );
                } else {
                    let _ = self.0.execute(
                        "INSERT INTO category(name, sort_order) VALUES(?,?) ON CONFLICT(name) DO NOTHING",
                        params![name, next],
                    );
                }
            }
        }
        for hidden in [false, true] {
            let (Some(novel_id), Some(anime_id)) = (
                self.default_shelf_for_kind_scoped("novel", hidden),
                self.default_shelf_for_kind_scoped("anime", hidden),
            ) else {
                continue;
            };
            let h = hidden as i64;
            let _ = self.0.execute(
                "UPDATE manga SET category_id=? WHERE category_id=0 AND COALESCE(hidden,0)=? AND source LIKE 'lnreader:%'",
                params![novel_id, h],
            );
            let _ = self.0.execute(
                "UPDATE manga SET category_id=? WHERE category_id=0 AND COALESCE(hidden,0)=? AND source LIKE 'anime:%'",
                params![anime_id, h],
            );
        }
    }

    /// One category row by id (either partition), tolerant of schemas
    /// without the `hidden` column (reads as main).
    pub fn category_by_id(&self, id: i64) -> Option<Category> {
        let expr = if self.flags().category_hidden { "COALESCE(hidden,0)" } else { "0" };
        let sql = format!("SELECT id,name,sort_order,{expr} FROM category WHERE id=?");
        self.0
            .query_row(&sql, [id], |r| Ok(Category { id: r.get(0)?, name: r.get(1)?, sort_order: r.get(2)?, hidden: r.get::<_, i64>(3).unwrap_or(0) != 0 }))
            .optional()
            .ok()
            .flatten()
    }

    /// Hidden series created before partitions existed may still point at
    /// main-partition shelves. Re-point each at the Hidden shelf of the same
    /// name (created on demand), else its kind's Hidden default. Idempotent:
    /// after repair their rows already point at Hidden shelves.
    pub fn repair_hidden_categories(&self) {
        if !self.flags().category_hidden || !self.has_hidden_column() {
            return;
        }
        for m in self.all_manga() {
            if !m.hidden {
                continue;
            }
            let cur = self.manga_category(m.id);
            if cur == 0 {
                continue;
            }
            match self.category_by_id(cur) {
                Some(c) if c.hidden => {}
                Some(c) => {
                    let target = self
                        .find_or_create_category(&c.name, true)
                        .unwrap_or_else(|_| self.default_shelf_for_kind_scoped(crate::source::kind_of(&m.source), true).unwrap_or(0));
                    self.set_manga_category(m.id, target);
                }
                None => {
                    let target = self.default_shelf_for_kind_scoped(crate::source::kind_of(&m.source), true).unwrap_or(0);
                    self.set_manga_category(m.id, target);
                }
            }
        }
    }

    /// The shelf a series lands on when it moves to the other partition:
    /// same-named shelf in the target partition (created on demand), else
    /// the kind's default shelf there. Shelf 0 ("Default comics") maps to
    /// the kind default of the target partition.
    pub fn partition_category_for(&self, manga_id: i64, to_hidden: bool) -> i64 {
        let kind = self.manga(manga_id).map(|m| crate::source::kind_of(&m.source).to_string()).unwrap_or_else(|| "manga".into());
        let fallback = || self.default_shelf_for_kind_scoped(&kind, to_hidden).unwrap_or(0);
        let cur = self.manga_category(manga_id);
        if cur == 0 {
            return fallback();
        }
        match self.category_by_id(cur) {
            Some(c) if c.hidden == to_hidden => cur,
            Some(c) => self.find_or_create_category(&c.name, to_hidden).unwrap_or_else(|_| fallback()),
            None => fallback(),
        }
    }

    /// Moves a series row to a partition with a new shelf (folder moves are
    /// the caller's job — see the `set_hidden` command).
    pub fn move_to_partition(&self, manga_id: i64, hidden: bool, category_id: i64) {
        if self.has_hidden_column() {
            let _ = self.0.execute(
                "UPDATE manga SET hidden=?, category_id=? WHERE id=?",
                params![hidden as i64, category_id, manga_id],
            );
        } else {
            let _ = self.0.execute("UPDATE manga SET category_id=? WHERE id=?", params![category_id, manga_id]);
        }
    }
    /// Creates a user category. Returns Err on a blank/duplicate name.
    #[allow(dead_code)]
    pub fn create_category(&self, name: &str) -> Result<i64> {
        self.create_category_scoped(name, false)
    }

    /// Partition-scoped create: the same name may exist once per partition.
    pub fn create_category_scoped(&self, name: &str, hidden: bool) -> Result<i64> {
        let name = normalize_category_name(name)?;
        let with_hidden = self.flags().category_hidden;
        let next = if with_hidden {
            self.0
                .query_row("SELECT COALESCE(MAX(sort_order), -1) + 1 FROM category WHERE COALESCE(hidden,0)=?", [hidden as i64], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
        } else {
            self.0
                .query_row("SELECT COALESCE(MAX(sort_order), -1) + 1 FROM category", [], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
        };
        let row = if with_hidden {
            self.0.query_row(
                "INSERT INTO category(name, sort_order, hidden) VALUES(?,?,?) RETURNING id",
                params![name, next, hidden as i64],
                |r| r.get(0),
            )
        } else {
            self.0.query_row(
                "INSERT INTO category(name, sort_order) VALUES(?,?) RETURNING id",
                params![name, next],
                |r| r.get(0),
            )
        };
        row.map_err(|e| anyhow::anyhow!("category \"{name}\" already exists or could not be created: {e}"))
    }

    /// Finds a shelf by (case-insensitive) name in one partition, creating
    /// it when missing. Used when a series moves partitions and its shelf
    /// name must be mirrored there.
    pub fn find_or_create_category(&self, name: &str, hidden: bool) -> Result<i64> {
        let with_hidden = self.flags().category_hidden;
        let lookup = |db: &Db| -> Result<i64> {
            if with_hidden {
                Ok(db.0.query_row(
                    "SELECT id FROM category WHERE name=? COLLATE NOCASE AND COALESCE(hidden,0)=?",
                    params![name, hidden as i64],
                    |r| r.get::<_, i64>(0),
                )?)
            } else {
                Ok(db.0.query_row("SELECT id FROM category WHERE name=? COLLATE NOCASE", [name], |r| r.get::<_, i64>(0))?)
            }
        };
        if let Ok(id) = lookup(self) {
            return Ok(id);
        }
        match self.create_category_scoped(name, hidden) {
            Ok(id) => Ok(id),
            Err(_) => lookup(self),
        }
    }

    /// Every shelf in both partitions (backup/misc), ordered for display.
    pub fn categories(&self) -> Vec<Category> {
        let expr = if self.flags().category_hidden { "COALESCE(hidden,0)" } else { "0" };
        let sql = format!("SELECT id,name,sort_order,{expr} FROM category ORDER BY sort_order ASC, id ASC");
        let mut st = match self.0.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map([], |r| Ok(Category { id: r.get(0)?, name: r.get(1)?, sort_order: r.get(2)?, hidden: r.get::<_, i64>(3).unwrap_or(0) != 0 }))
            .map(|it| it.filter_map(|x| x.ok()).collect())
            .unwrap_or_default()
    }

    /// Shelves of ONE partition (main app or Hidden section), display order.
    pub fn categories_in(&self, hidden: bool) -> Vec<Category> {
        self.categories().into_iter().filter(|c| c.hidden == hidden).collect()
    }

    pub fn rename_category(&self, id: i64, name: &str) -> Result<()> {
        anyhow::ensure!(!self.builtin_shelf_ids().contains(&id), "the built-in default shelves can't be renamed");
        let name = normalize_category_name(name)?;
        self.0
            .execute("UPDATE category SET name=? WHERE id=?", params![name, id])
            .map_err(|e| anyhow::anyhow!("could not rename category: {e}"))?;
        Ok(())
    }

    /// Deletes a category. Its series move back to their kind's default shelf
    /// (Tachiyomi behaviour); nothing is removed from the library. The
    /// built-in kind shelves themselves can't be deleted.
    pub fn delete_category(&self, id: i64) {
        if self.builtin_shelf_ids().contains(&id) {
            return;
        }
        // Fall back to the deleted shelf's OWN partition defaults (a Hidden
        // shelf's series land on Hidden kind defaults, never main ones).
        let partition_hidden = self.category_by_id(id).map(|c| c.hidden).unwrap_or(false);
        if let Ok(tx) = self.0.unchecked_transaction() {
            // Fall back per-kind: novels → "Default Light Novels", anime →
            // "Default Anime", manga → shelf 0 ("Default comics").
            let novel_id = self.default_shelf_for_kind_scoped("novel", partition_hidden).unwrap_or(0);
            let anime_id = self.default_shelf_for_kind_scoped("anime", partition_hidden).unwrap_or(0);
            let _ = tx.execute(
                "UPDATE manga SET category_id=CASE WHEN source LIKE 'lnreader:%' THEN ? WHEN source LIKE 'anime:%' THEN ? ELSE 0 END WHERE category_id=?",
                params![novel_id, anime_id, id],
            );
            let _ = tx.execute("UPDATE manga SET category_id=0 WHERE category_id=?", [id]);
            let _ = tx.execute("DELETE FROM category WHERE id=?", [id]);
            let _ = tx.commit();
        }
    }

    /// Moves a category in shelf order (within its own partition). Display
    /// only — it never changes a series' contents.
    pub fn move_category(&self, id: i64, delta: i64) {
        let partition_hidden = self.category_by_id(id).map(|c| c.hidden).unwrap_or(false);
        let list = self.categories_in(partition_hidden);
        let Some(pos) = list.iter().position(|c| c.id == id) else { return };
        let target = (pos as i64 + delta).clamp(0, list.len() as i64 - 1) as usize;
        if pos == target {
            return;
        }
        let other = list[target].id;
        let (a, b) = (list[pos].sort_order, list[target].sort_order);
        let _ = self.0.execute("UPDATE category SET sort_order=? WHERE id=?", params![b, id]);
        let _ = self.0.execute("UPDATE category SET sort_order=? WHERE id=?", params![a, other]);
    }

    /// Shelf a series belongs to (0 = "Default comics"). Unknown series report 0.
    pub fn manga_category(&self, manga_id: i64) -> i64 {
        self.0
            .query_row("SELECT category_id FROM manga WHERE id=?", [manga_id], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
    }

    /// Every series' shelf in one scan (vs. a query per library row).
    pub fn manga_categories(&self) -> std::collections::HashMap<i64, i64> {
        let expr = if self.flags().category { "COALESCE(category_id,0)" } else { "0" };
        let sql = format!("SELECT id,{expr} FROM manga");
        let mut out = std::collections::HashMap::new();
        if let Ok(mut st) = self.0.prepare(&sql) {
            if let Ok(rows) = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1).unwrap_or(0)))) {
                for row in rows.flatten() {
                    out.insert(row.0, row.1);
                }
            }
        }
        out
    }

    /// Moves a series to a category (0 = "Default comics").
    pub fn set_manga_category(&self, manga_id: i64, category_id: i64) {
        let _ = self
            .0
            .execute("UPDATE manga SET category_id=? WHERE id=?", params![category_id, manga_id]);
    }

    // ---------- tracker links ----------

    pub fn tracker_token(&self, service: &str) -> Option<String> {
        self.setting(&format!("tracker_token_{service}")).filter(|s| !s.trim().is_empty())
    }
    pub fn set_tracker_token(&self, service: &str, token: &str) {
        if token.trim().is_empty() {
            let _ = self.0.execute("DELETE FROM settings WHERE k=?", [format!("tracker_token_{service}")]);
        } else {
            self.set_setting(&format!("tracker_token_{service}"), token.trim());
        }
    }

    /// (remote_id, remote_title) linked for this series + service, if any.
    pub fn tracker_link(&self, manga_id: i64, service: &str) -> Option<(String, String)> {
        self.0
            .query_row(
                "SELECT remote_id, COALESCE(remote_title,'') FROM tracker_link WHERE manga_id=? AND service=?",
                params![manga_id, service],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn set_tracker_link(&self, manga_id: i64, service: &str, remote_id: &str, remote_title: &str) {
        let _ = self.0.execute(
            "INSERT INTO tracker_link(manga_id,service,remote_id,remote_title) VALUES(?,?,?,?)
             ON CONFLICT(manga_id,service) DO UPDATE SET remote_id=excluded.remote_id, remote_title=excluded.remote_title",
            params![manga_id, service, remote_id, remote_title],
        );
    }

    /// Migration: re-point a series at a different source entry (new source + key),
    /// carrying library membership, category, progress, bookmarks, reader settings
    /// and tracker links over. Chapter rows are matched by number-or-name in
    /// `apply_migration_progress`; this only moves the series-level data.
    pub fn migrate_manga(&self, manga_id: i64, new_source: &str, new_key: &str) -> Result<i64> {
        let old = self.manga(manga_id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
        if old.source == new_source && old.key == new_key {
            return Ok(manga_id);
        }
        // reuse the destination row if the same series already exists there
        let dest = self.0.query_row(
            "SELECT id FROM manga WHERE source=? AND key=?",
            params![new_source, new_key],
            |r| r.get::<_, i64>(0),
        ).optional().ok().flatten();
        let fav = old.favorite;
        let cat = self.manga_category(manga_id);
        let ad = self.manga_auto_download(manga_id);
        let title = old.title.clone();
        // The destination row takes the migrating series' partition: a
        // Hidden series stays Hidden across a source migration.
        let hid = old.hidden as i64;
        let tx = self.0.unchecked_transaction()?;
        let target = match dest {
            Some(id) => {
                if self.has_hidden_column() {
                    tx.execute(
                        "UPDATE manga SET favorite=favorite|?, category_id=?, auto_download=?, title=?, hidden=? WHERE id=?",
                        params![fav as i64, cat, ad as i64, title, hid, id],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE manga SET favorite=favorite|?, category_id=?, auto_download=?, title=? WHERE id=?",
                        params![fav as i64, cat, ad as i64, title, id],
                    )?;
                }
                id
            }
            None => {
                if self.has_hidden_column() {
                    tx.execute(
                        "INSERT INTO manga(source,key,title,cover,description,author,artist,genres,status,favorite,added_at,category_id,auto_download,hidden) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                        params![new_source, new_key, old.title, old.cover, old.description, old.author, old.artist, old.genres, old.status, fav as i64, crate::db::now(), cat, ad as i64, hid],
                    )?;
                } else {
                    tx.execute(
                        "INSERT INTO manga(source,key,title,cover,description,author,artist,genres,status,favorite,added_at,category_id,auto_download) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
                        params![new_source, new_key, old.title, old.cover, old.description, old.author, old.artist, old.genres, old.status, fav as i64, crate::db::now(), cat, ad as i64],
                    )?;
                }
                tx.last_insert_rowid()
            }
        };
        // reader settings + tracker links follow the series
        let _ = tx.execute(
            "INSERT INTO manga_reader(manga_id,mode,rtl,dual) SELECT ?,mode,rtl,dual FROM manga_reader WHERE manga_id=?
             ON CONFLICT(manga_id) DO NOTHING",
            params![target, manga_id],
        );
        let _ = tx.execute(
            "INSERT INTO tracker_link(manga_id,service,remote_id,remote_title) SELECT ?,service,remote_id,remote_title FROM tracker_link WHERE manga_id=?
             ON CONFLICT(manga_id,service) DO NOTHING",
            params![target, manga_id],
        );
        if target != manga_id {
            // old row + its chapters are dropped by the caller after progress transfer
            let _ = tx.execute("DELETE FROM manga_reader WHERE manga_id=?", [manga_id]);
            let _ = tx.execute("DELETE FROM tracker_link WHERE manga_id=?", [manga_id]);
            let _ = tx.execute("DELETE FROM manga WHERE id=?", [manga_id]);
        }
        tx.commit()?;
        Ok(target)
    }

    /// Copies read state / progress / bookmarks from the old series' chapters onto
    /// the new series' chapter rows, matched by chapter number first, then name.
    /// `old_chapters` are the rows captured before migration; `new_chapters` the
    /// destination's rows after its chapter list was fetched.
    pub fn apply_migration_progress(&self, _new_id: i64, old_chapters: &[Chapter], new_chapters: &[Chapter]) {
        use std::collections::HashMap;
        let by_number: HashMap<i64, &Chapter> = new_chapters.iter().map(|c| (chap_number_key(c), c)).filter(|(k, _)| *k != i64::MIN).collect();
        let by_name: HashMap<String, &Chapter> = new_chapters.iter().map(|c| (c.name.trim().to_lowercase(), c)).collect();
        for o in old_chapters {
            let target = by_number.get(&chap_number_key(o)).copied()
                .or_else(|| by_name.get(&o.name.trim().to_lowercase()).copied());
            let Some(t) = target else { continue };
            let _ = self.0.execute(
                "UPDATE chapter SET read=MAX(read,?), last_page=MAX(last_page,?), bookmark=MAX(bookmark,?) WHERE id=?",
                params![o.read as i64, o.last_page, o.bookmark as i64, t.id],
            );
        }
    }

    /// Read-chapters count for a series (chapters marked read) — the number trackers show.
    pub fn read_chapter_count(&self, manga_id: i64) -> i64 {
        self.0
            .query_row("SELECT COUNT(*) FROM chapter WHERE manga_id=? AND read=1", [manga_id], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
    }

    // ---------- auto-download ----------

    /// Per-series auto-download inclusion (opt-out): true unless the user
    /// excluded this series on its page. Stored values: 1 = included,
    /// 0 = explicitly excluded (new opt-out UI), 2 = legacy row that was never
    /// opted in under the old opt-in scheme (migrated to excluded on open).
    pub fn manga_auto_download(&self, manga_id: i64) -> bool {
        self.0
            .query_row("SELECT auto_download FROM manga WHERE id=?", [manga_id], |r| r.get::<_, i64>(0))
            .map(|v| v == 1)
            .unwrap_or(true)
    }

    pub fn set_manga_auto_download(&self, manga_id: i64, on: bool) {
        // `on` = included (new chapters auto-download); off = explicitly excluded.
        let _ = self
            .0
            .execute("UPDATE manga SET auto_download=? WHERE id=?", params![on as i64, manga_id]);
    }

    // ---------- per-series anime audio (Sub/Dub) override ----------

    /// Per-series episode-audio override ("sub" | "dub" | "auto"), or None
    /// when the series follows the global default. Tolerant of schemas
    /// without the table (minimal test DBs).
    pub fn manga_audio_pref(&self, manga_id: i64) -> Option<String> {
        self.0
            .query_row("SELECT pref FROM manga_audio_pref WHERE manga_id=?", [manga_id], |r| r.get::<_, String>(0))
            .optional()
            .ok()
            .flatten()
            .filter(|v| matches!(v.as_str(), "sub" | "dub" | "auto"))
    }

    pub fn set_manga_audio_pref(&self, manga_id: i64, pref: &str) {
        let _ = self.0.execute(
            "INSERT INTO manga_audio_pref(manga_id,pref) VALUES(?,?)
             ON CONFLICT(manga_id) DO UPDATE SET pref=excluded.pref",
            params![manga_id, pref],
        );
    }

    pub fn clear_manga_audio_pref(&self, manga_id: i64) {
        let _ = self.0.execute("DELETE FROM manga_audio_pref WHERE manga_id=?", [manga_id]);
    }

    // ---------- per-series anime quality override ----------

    /// Per-series video-quality override ("2160" | "1080" | "720" | "480" |
    /// "360" | "auto"), or None when the series follows the global default.
    /// Tolerant of schemas without the table (minimal test DBs).
    pub fn manga_quality_pref(&self, manga_id: i64) -> Option<String> {
        self.0
            .query_row("SELECT pref FROM manga_quality_pref WHERE manga_id=?", [manga_id], |r| r.get::<_, String>(0))
            .optional()
            .ok()
            .flatten()
            .filter(|v| crate::source::valid_quality_pref(v))
    }

    pub fn set_manga_quality_pref(&self, manga_id: i64, pref: &str) {
        let _ = self.0.execute(
            "INSERT INTO manga_quality_pref(manga_id,pref) VALUES(?,?)
             ON CONFLICT(manga_id) DO UPDATE SET pref=excluded.pref",
            params![manga_id, pref],
        );
    }

    pub fn clear_manga_quality_pref(&self, manga_id: i64) {
        let _ = self.0.execute("DELETE FROM manga_quality_pref WHERE manga_id=?", [manga_id]);
    }

    // ---------- sync timestamps (sidecar; see syncdoc.rs) ----------

    fn sync_set_ts(&self, entity: &str, field: &str, ts: i64) {
        let kind = if field == "lib" { "series" } else { "chapter" };
        let _ = self.0.execute(
            "INSERT INTO sync_ts(kind,entity,field,ts) VALUES(?,?,?,?) ON CONFLICT(kind,entity,field) DO UPDATE SET ts=excluded.ts",
            params![kind, entity, field, ts],
        );
    }

    pub fn sync_add_tomb(&self, canon: &str, ts: i64) {
        let _ = self.0.execute(
            "INSERT INTO sync_tombs(kind,entity,ts) VALUES('series',?,?) ON CONFLICT(kind,entity) DO UPDATE SET ts=MAX(ts,excluded.ts)",
            params![canon, ts],
        );
    }

    pub fn sync_tombstones(&self) -> Vec<(String, i64)> {
        let Ok(mut st) = self.0.prepare("SELECT entity,ts FROM sync_tombs WHERE kind='series'") else { return vec![] };
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)));
        rows.map(|it| it.filter_map(|r| r.ok()).collect()).unwrap_or_default()
    }

    pub fn sync_lib_ts_by_canon(&self, canon: &str) -> Option<i64> {
        self.0
            .query_row("SELECT ts FROM sync_ts WHERE kind='series' AND entity=? AND field='lib'", [canon], |r| r.get::<_, i64>(0))
            .ok()
    }

    /// (read_ts, bookmark_ts) per chapter id, for the given chapter ids —
    /// ONE query for the batch (was: a fresh `chapters()` load plus two
    /// queries per chapter, on every sync export/merge cycle).
    pub fn sync_chapter_ts(&self, chapter_ids: &[i64]) -> std::collections::HashMap<i64, (i64, i64)> {
        let mut out: std::collections::HashMap<i64, (i64, i64)> = chapter_ids.iter().map(|id| (*id, (0, 0))).collect();
        if chapter_ids.is_empty() {
            return out;
        }
        let placeholders = chapter_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!("SELECT entity,field,ts FROM sync_ts WHERE kind='chapter' AND field IN ('read','bm') AND entity IN ({placeholders})");
        let params: Vec<String> = chapter_ids.iter().map(|i| i.to_string()).collect();
        if let Ok(mut st) = self.0.prepare(&sql) {
            if let Ok(rows) = st.query_map(rusqlite::params_from_iter(params.iter()), |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))) {
                for row in rows.flatten() {
                    if let Ok(id) = row.0.parse::<i64>() {
                        let e = out.entry(id).or_default();
                        if row.1 == "read" {
                            e.0 = row.2;
                        } else {
                            e.1 = row.2;
                        }
                    }
                }
            }
        }
        out
    }

    /// dl timestamps for a batch of chapter ids (one query).
    pub fn sync_dl_ts_map(&self, chapter_ids: &[i64]) -> std::collections::HashMap<i64, i64> {
        let mut out = std::collections::HashMap::new();
        if chapter_ids.is_empty() {
            return out;
        }
        let placeholders = chapter_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!("SELECT entity,ts FROM sync_ts WHERE kind='chapter' AND field='dl' AND entity IN ({placeholders})");
        let params: Vec<String> = chapter_ids.iter().map(|i| i.to_string()).collect();
        if let Ok(mut st) = self.0.prepare(&sql) {
            if let Ok(rows) = st.query_map(rusqlite::params_from_iter(params.iter()), |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) {
                for row in rows.flatten() {
                    if let Ok(id) = row.0.parse::<i64>() {
                        out.insert(id, row.1);
                    }
                }
            }
        }
        out
    }

    pub fn sync_dl_ts(&self, _manga_id: i64, chapter_id: i64) -> Option<i64> {
        self.0
            .query_row(
                "SELECT ts FROM sync_ts WHERE kind='chapter' AND entity=? AND field='dl'",
                [chapter_id.to_string()],
                |r| r.get::<_, i64>(0),
            )
            .ok()
    }

    pub fn sync_set_dl_ts(&self, _manga_id: i64, chapter_id: i64, ts: i64) {
        self.sync_set_ts(&chapter_id.to_string(), "dl", ts);
    }

    /// Record a local chapter download/deletion with a fresh timestamp.
    pub fn sync_mark_downloaded(&self, chapter_id: i64, _downloaded: bool) {
        self.sync_set_ts(&chapter_id.to_string(), "dl", now());
    }

    pub fn sync_deleted_chapters(&self, _canon: &str) -> Vec<crate::syncdoc::TombRec> {
        vec![]
    }

    pub fn sync_apply_read(&self, chapter_id: i64, read: bool, ts: i64) {
        let _ = self.0.execute(
            "UPDATE chapter SET read=?, last_page=CASE WHEN ?=1 THEN last_page ELSE 0 END, read_at=? WHERE id=?",
            params![read as i64, read as i64, if read { ts } else { 0 }, chapter_id],
        );
        self.sync_set_ts(&chapter_id.to_string(), "read", ts);
    }

    pub fn sync_apply_bookmark(&self, chapter_id: i64, bookmark: bool, ts: i64) {
        let _ = self.0.execute("UPDATE chapter SET bookmark=? WHERE id=?", params![bookmark as i64, chapter_id]);
        self.sync_set_ts(&chapter_id.to_string(), "bm", ts);
    }

    pub fn sync_set_favorite(&self, manga_id: i64, fav: bool, ts: i64) {
        let _ = self.0.execute(
            "UPDATE manga SET favorite=?, added_at=? WHERE id=?",
            params![fav as i64, if fav { ts } else { 0 }, manga_id],
        );
        if let Some(m) = self.manga(manga_id) {
            let canon = crate::syncdoc::canonical_id(&m.source, &m.title);
            self.sync_set_ts(&canon, "lib", ts);
            if !fav {
                self.sync_add_tomb(&canon, ts);
            }
        }
    }

    pub fn sync_insert_series(&self, s: &crate::syncdoc::SeriesRec) -> Result<i64> {
        let id = self.0.query_row(
            "INSERT INTO manga(source,key,title,cover,favorite,added_at) VALUES(?,?,?,?,1,?) RETURNING id",
            params![s.source, s.key, s.title, s.cover, s.lib_ts],
            |r| r.get::<_, i64>(0),
        )?;
        let canon = crate::syncdoc::canonical_id(&s.source, &s.title);
        self.sync_set_ts(&canon, "lib", s.lib_ts);
        for ch in &s.chapters {
            let _ = self.0.execute(
                "INSERT OR IGNORE INTO chapter(manga_id,key,name,scanlator,read,bookmark) VALUES(?,?,?,?,?,?)",
                params![id, ch.key, ch.name, ch.scanlator, ch.read as i64, ch.bookmark as i64],
            );
        }
        Ok(id)
    }

    pub fn sync_update_series_meta(&self, manga_id: i64, s: &crate::syncdoc::SeriesRec) {
        let _ = self.0.execute(
            "UPDATE manga SET key=CASE WHEN ?<>'' THEN ? ELSE key END, title=CASE WHEN ?<>'' THEN ? ELSE title END, cover=COALESCE(?,cover) WHERE id=?",
            params![s.key, s.key, s.title, s.title, s.cover, manga_id],
        );
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn library_flow() {
        let db = Db(Connection::open_in_memory().unwrap(), std::sync::OnceLock::new());
        db.0.execute_batch("PRAGMA foreign_keys=ON; CREATE TABLE manga(id INTEGER PRIMARY KEY, source TEXT NOT NULL, key TEXT NOT NULL, title TEXT NOT NULL, cover TEXT, description TEXT DEFAULT '', author TEXT DEFAULT '', artist TEXT DEFAULT '', genres TEXT DEFAULT '', status TEXT DEFAULT '', favorite INTEGER DEFAULT 0, added_at INTEGER DEFAULT 0, UNIQUE(source,key));
          CREATE TABLE chapter(id INTEGER PRIMARY KEY, manga_id INTEGER NOT NULL REFERENCES manga(id) ON DELETE CASCADE, key TEXT NOT NULL, name TEXT NOT NULL, number REAL DEFAULT -1, scanlator TEXT DEFAULT '', date INTEGER DEFAULT 0, ord INTEGER DEFAULT 0, read INTEGER DEFAULT 0, last_page INTEGER DEFAULT 0, read_at INTEGER DEFAULT 0, bookmark INTEGER DEFAULT 0, UNIQUE(manga_id,key));").unwrap();
        let e = MangaEntry { key: "k".into(), title: "T".into(), ..Default::default() };
        let id = db.upsert_manga("s", &e).unwrap();
        assert_eq!(id, db.upsert_manga("s", &e).unwrap());
        db.set_favorite(id, true);
        let chs: Vec<ChapterEntry> = (0..3).rev().map(|i| ChapterEntry { key: i.to_string(), name: format!("c{i}"), ..Default::default() }).collect();
        db.save_chapters(id, &chs).unwrap();
        assert_eq!(db.library()[0].unread, 3);
        let list = db.chapters(id);
        assert_eq!(list[0].name, "c2");
        db.set_progress(list[0].id, 4, true);
        db.save_chapters(id, &chs).unwrap(); // refresh must preserve read state
        assert_eq!(db.library()[0].unread, 2);
        // history() filters on m.hidden; this legacy schema has no such column, so
        // add it before asserting (production DBs get it from Db::open's migration).
        db.0.execute("ALTER TABLE manga ADD COLUMN hidden INTEGER DEFAULT 0", []).unwrap();
        assert_eq!(db.history().len(), 1);
        db.0.execute_batch("CREATE TABLE manga_reader(manga_id INTEGER PRIMARY KEY REFERENCES manga(id) ON DELETE CASCADE, mode TEXT NOT NULL, rtl INTEGER NOT NULL, dual INTEGER NOT NULL);").unwrap();
        assert!(db.manga_reader(id).is_none());
        db.set_manga_reader(id, "paged", true, false);
        assert_eq!(db.manga_reader(id), Some(("paged".to_string(), true, false)));
        db.set_manga_reader(id, "webtoon", false, true);
        assert_eq!(db.manga_reader(id), Some(("webtoon".to_string(), false, true)));
        db.clear_manga_reader(id);
        assert!(db.manga_reader(id).is_none());
        let ids: Vec<i64> = db.chapters(id).iter().map(|c| c.id).collect();
        db.mark_ids(&ids, false);
        assert_eq!(db.library()[0].unread, 3);
        db.mark_ids(&ids[1..], true);
        assert_eq!(db.library()[0].unread, 1);
    }

    #[test]
    fn bookmark_survives_refresh_and_is_independent_of_read() {
        let db = Db(Connection::open_in_memory().unwrap(), std::sync::OnceLock::new());
        db.0.execute_batch("PRAGMA foreign_keys=ON; CREATE TABLE manga(id INTEGER PRIMARY KEY, source TEXT NOT NULL, key TEXT NOT NULL, title TEXT NOT NULL, cover TEXT, description TEXT DEFAULT '', author TEXT DEFAULT '', artist TEXT DEFAULT '', genres TEXT DEFAULT '', status TEXT DEFAULT '', favorite INTEGER DEFAULT 0, added_at INTEGER DEFAULT 0, UNIQUE(source,key));
          CREATE TABLE chapter(id INTEGER PRIMARY KEY, manga_id INTEGER NOT NULL REFERENCES manga(id) ON DELETE CASCADE, key TEXT NOT NULL, name TEXT NOT NULL, number REAL DEFAULT -1, scanlator TEXT DEFAULT '', date INTEGER DEFAULT 0, ord INTEGER DEFAULT 0, read INTEGER DEFAULT 0, last_page INTEGER DEFAULT 0, read_at INTEGER DEFAULT 0, bookmark INTEGER DEFAULT 0, UNIQUE(manga_id,key));").unwrap();
        let e = MangaEntry { key: "k".into(), title: "T".into(), ..Default::default() };
        let id = db.upsert_manga("s", &e).unwrap();
        let chs: Vec<ChapterEntry> = (0..3).rev().map(|i| ChapterEntry { key: i.to_string(), name: format!("c{i}"), ..Default::default() }).collect();
        db.save_chapters(id, &chs).unwrap();
        let list = db.chapters(id);
        assert!(list.iter().all(|c| !c.bookmark));

        db.set_bookmark(list[1].id, true); // c1
        // a refresh must preserve bookmarks, just like read state
        db.save_chapters(id, &chs).unwrap();
        let list = db.chapters(id);
        assert_eq!(list.iter().filter(|c| c.bookmark).map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["c1"]);

        // independent of read: marking read/unread doesn't clear it, and it doesn't affect unread counts
        db.mark_read(list[1].id, true);
        let list = db.chapters(id);
        assert!(list[1].bookmark && list[1].read);
        db.mark_read(list[1].id, false);
        let list = db.chapters(id);
        assert!(list[1].bookmark && !list[1].read);
        db.set_bookmark(list[1].id, false);
        assert!(db.chapters(id).iter().all(|c| !c.bookmark));
    }

    #[test]
    fn upsert_reuses_row_for_same_series_under_new_key() {
        // Suwayomi assigns a new internal id when a series is fetched again, so the same
        // series arrives with a different key. It must reuse the existing row (keeping its
        // chapters/progress), not insert a duplicate.
        let db = Db(Connection::open_in_memory().unwrap(), std::sync::OnceLock::new());
        db.0.execute_batch("CREATE TABLE manga(id INTEGER PRIMARY KEY, source TEXT NOT NULL, key TEXT NOT NULL, title TEXT NOT NULL, cover TEXT, description TEXT DEFAULT '', author TEXT DEFAULT '', artist TEXT DEFAULT '', genres TEXT DEFAULT '', status TEXT DEFAULT '', favorite INTEGER DEFAULT 0, added_at INTEGER DEFAULT 0, UNIQUE(source,key));
          CREATE TABLE chapter(id INTEGER PRIMARY KEY, manga_id INTEGER NOT NULL REFERENCES manga(id) ON DELETE CASCADE, key TEXT NOT NULL, name TEXT NOT NULL, number REAL DEFAULT -1, scanlator TEXT DEFAULT '', date INTEGER DEFAULT 0, ord INTEGER DEFAULT 0, read INTEGER DEFAULT 0, last_page INTEGER DEFAULT 0, read_at INTEGER DEFAULT 0, bookmark INTEGER DEFAULT 0, UNIQUE(manga_id,key));").unwrap();
        let src = "tachidesk:1";
        let first = db.upsert_manga(src, &MangaEntry { key: "33".into(), title: "Frieren".into(), ..Default::default() }).unwrap();
        db.set_favorite(first, true);
        db.save_chapters(first, &[ChapterEntry { key: "1".into(), name: "Ch. 1".into(), ..Default::default() }]).unwrap();

        // same series, new Suwayomi key, same title (different case)
        let second = db.upsert_manga(src, &MangaEntry { key: "51".into(), title: "frieren".into(), ..Default::default() }).unwrap();
        assert_eq!(first, second);
        assert_eq!(db.all_manga().len(), 1);
        assert_eq!(db.library().len(), 1);
        assert_eq!(db.manga(first).unwrap().key, "51"); // key follows the freshest fetch
        assert_eq!(db.chapters(first).len(), 1); // existing chapters/progress kept

        // a different series still gets its own row
        let other = db.upsert_manga(src, &MangaEntry { key: "52".into(), title: "Other".into(), ..Default::default() }).unwrap();
        assert_ne!(other, first);
        assert_eq!(db.all_manga().len(), 2);
    }

    #[test]
    fn dedupe_merges_duplicate_series() {
        let db = Db(Connection::open_in_memory().unwrap(), std::sync::OnceLock::new());
        db.0.execute_batch("CREATE TABLE manga(id INTEGER PRIMARY KEY, source TEXT NOT NULL, key TEXT NOT NULL, title TEXT NOT NULL, cover TEXT, description TEXT DEFAULT '', author TEXT DEFAULT '', artist TEXT DEFAULT '', genres TEXT DEFAULT '', status TEXT DEFAULT '', favorite INTEGER DEFAULT 0, added_at INTEGER DEFAULT 0, UNIQUE(source,key));
          CREATE TABLE chapter(id INTEGER PRIMARY KEY, manga_id INTEGER NOT NULL REFERENCES manga(id) ON DELETE CASCADE, key TEXT NOT NULL, name TEXT NOT NULL, number REAL DEFAULT -1, scanlator TEXT DEFAULT '', date INTEGER DEFAULT 0, ord INTEGER DEFAULT 0, read INTEGER DEFAULT 0, last_page INTEGER DEFAULT 0, read_at INTEGER DEFAULT 0, bookmark INTEGER DEFAULT 0, UNIQUE(manga_id,key));
          CREATE TABLE manga_reader(manga_id INTEGER PRIMARY KEY REFERENCES manga(id) ON DELETE CASCADE, mode TEXT NOT NULL, rtl INTEGER NOT NULL, dual INTEGER NOT NULL);").unwrap();
        let src = "tachidesk:1";
        let a = db.upsert_manga(src, &MangaEntry { key: "33".into(), title: "Frieren".into(), ..Default::default() }).unwrap();
        db.set_favorite(a, true);
        db.save_chapters(a, &[
            ChapterEntry { key: "147".into(), name: "Chapter 147".into(), ..Default::default() },
            ChapterEntry { key: "146".into(), name: "Chapter 146".into(), ..Default::default() },
        ]).unwrap();
        // the twin: same series, different key (inserted directly, bypassing upsert)
        let b = {
            let e = MangaEntry { key: "51".into(), title: "Frieren".into(), ..Default::default() };
            db.0.query_row("INSERT INTO manga(source,key,title,cover,favorite) VALUES(?,?,?,?,1) RETURNING id", params![src, e.key, e.title, e.cover], |r| r.get::<_, i64>(0)).unwrap()
        };
        db.save_chapters(b, &[ChapterEntry { key: "148".into(), name: "Chapter 148".into(), ..Default::default() }]).unwrap();
        let at = db.chapters(a);
        db.set_progress(at[0].id, 3, true);
        db.set_bookmark(at[1].id, true);
        db.set_manga_reader(b, "webtoon", true, false);

        db.dedupe_manga();

        let all = db.all_manga();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, a);
        assert!(all[0].favorite);
        assert_eq!(db.library().len(), 1);
        let chs = db.chapters(a);
        assert_eq!(chs.len(), 3); // 148 moved over; 147/146 kept with their progress
        let c147 = chs.iter().find(|c| c.key == "147").unwrap();
        assert!(c147.read && c147.last_page == 3);
        assert!(chs.iter().find(|c| c.key == "146").unwrap().bookmark);
        assert_eq!(db.manga_reader(a), Some(("webtoon".to_string(), true, false))); // borrowed from twin
    }

    fn test_db() -> Db {
        let db = Db(Connection::open_in_memory().unwrap(), std::sync::OnceLock::new());
        db.0.execute_batch("PRAGMA foreign_keys=ON;
          CREATE TABLE manga(id INTEGER PRIMARY KEY, source TEXT NOT NULL, key TEXT NOT NULL, title TEXT NOT NULL, cover TEXT, description TEXT DEFAULT '', author TEXT DEFAULT '', artist TEXT DEFAULT '', genres TEXT DEFAULT '', status TEXT DEFAULT '', favorite INTEGER DEFAULT 0, added_at INTEGER DEFAULT 0, category_id INTEGER DEFAULT 0, auto_download INTEGER DEFAULT 1, hidden INTEGER DEFAULT 0, lib_order INTEGER DEFAULT 0, UNIQUE(source,key));
          CREATE TABLE chapter(id INTEGER PRIMARY KEY, manga_id INTEGER NOT NULL REFERENCES manga(id) ON DELETE CASCADE, key TEXT NOT NULL, name TEXT NOT NULL, number REAL DEFAULT -1, scanlator TEXT DEFAULT '', date INTEGER DEFAULT 0, ord INTEGER DEFAULT 0, read INTEGER DEFAULT 0, last_page INTEGER DEFAULT 0, read_at INTEGER DEFAULT 0, bookmark INTEGER DEFAULT 0, first_seen INTEGER DEFAULT 0, UNIQUE(manga_id,key));
          CREATE TABLE category(id INTEGER PRIMARY KEY, name TEXT NOT NULL COLLATE NOCASE, sort_order INTEGER DEFAULT 0, hidden INTEGER DEFAULT 0, UNIQUE(name, hidden));
          CREATE TABLE IF NOT EXISTS hidden_sources(source TEXT PRIMARY KEY, ext_pkg TEXT DEFAULT '');
          CREATE TABLE IF NOT EXISTS hidden_extensions(pkg TEXT NOT NULL, kind TEXT NOT NULL, PRIMARY KEY(pkg, kind));
          CREATE TABLE settings(k TEXT PRIMARY KEY, v TEXT);
          CREATE TABLE manga_reader(manga_id INTEGER PRIMARY KEY REFERENCES manga(id) ON DELETE CASCADE, mode TEXT NOT NULL, rtl INTEGER NOT NULL, dual INTEGER NOT NULL);").unwrap();
        db
    }

    #[test]
    fn manga_audio_pref_override_roundtrip_and_resolution() {
        let db = test_db();
        let (a, b, _) = seed_two_library_series(&db);
        db.0.execute_batch("CREATE TABLE IF NOT EXISTS manga_audio_pref(manga_id INTEGER PRIMARY KEY REFERENCES manga(id) ON DELETE CASCADE, pref TEXT NOT NULL);").unwrap();
        // No override yet: follows the global default.
        assert!(db.manga_audio_pref(a).is_none());
        db.set_setting("anime_audio_pref", "dub");
        assert_eq!(crate::state::anime_audio_pref_for(&db, a), "dub");
        // Per-series override wins over the global default.
        db.set_manga_audio_pref(a, "sub");
        assert_eq!(db.manga_audio_pref(a).as_deref(), Some("sub"));
        assert_eq!(crate::state::anime_audio_pref_for(&db, a), "sub");
        // Other series are unaffected.
        assert_eq!(crate::state::anime_audio_pref_for(&db, b), "dub");
        // Changing the global default does not move an overridden series.
        db.set_setting("anime_audio_pref", "auto");
        assert_eq!(crate::state::anime_audio_pref_for(&db, a), "sub");
        assert_eq!(crate::state::anime_audio_pref_for(&db, b), "auto");
        // Clearing returns to following the global default.
        db.clear_manga_audio_pref(a);
        assert!(db.manga_audio_pref(a).is_none());
        assert_eq!(crate::state::anime_audio_pref_for(&db, a), "auto");
        // Garbage stored values never leak through the tolerant read.
        db.0.execute("INSERT INTO manga_audio_pref(manga_id,pref) VALUES(?,?) ON CONFLICT(manga_id) DO UPDATE SET pref=excluded.pref", params![a, "bogus"]).unwrap();
        assert!(db.manga_audio_pref(a).is_none());
    }

    #[test]
    fn manga_quality_pref_override_roundtrip_and_resolution() {
        let db = test_db();
        let (a, b, _) = seed_two_library_series(&db);
        db.0.execute_batch("CREATE TABLE IF NOT EXISTS manga_quality_pref(manga_id INTEGER PRIMARY KEY REFERENCES manga(id) ON DELETE CASCADE, pref TEXT NOT NULL);").unwrap();
        // Global default is 1080p when nothing is stored.
        assert_eq!(crate::state::anime_quality_pref(&db), "1080");
        assert_eq!(crate::state::anime_quality_pref_for(&db, a), "1080");
        // Global change applies to series without an override.
        db.set_setting("anime_quality_pref", "720");
        assert_eq!(crate::state::anime_quality_pref_for(&db, a), "720");
        // Per-series override wins over the global default.
        db.set_manga_quality_pref(a, "2160");
        assert_eq!(db.manga_quality_pref(a).as_deref(), Some("2160"));
        assert_eq!(crate::state::anime_quality_pref_for(&db, a), "2160");
        assert_eq!(crate::state::anime_quality_pref_for(&db, b), "720");
        // Clearing returns to following the global default.
        db.clear_manga_quality_pref(a);
        assert!(db.manga_quality_pref(a).is_none());
        assert_eq!(crate::state::anime_quality_pref_for(&db, a), "720");
        // Garbage stored values never leak through.
        db.set_setting("anime_quality_pref", "bogus");
        assert_eq!(crate::state::anime_quality_pref(&db), "1080");
    }

    fn seed_two_library_series(db: &Db) -> (i64, i64, i64) {
        let a = db.upsert_manga("s", &MangaEntry { key: "a".into(), title: "A".into(), ..Default::default() }).unwrap();
        let b = db.upsert_manga("s", &MangaEntry { key: "b".into(), title: "B".into(), ..Default::default() }).unwrap();
        db.set_favorite(a, true);
        db.set_favorite(b, true);
        (a, b, 0)
    }

    #[test]
    fn categories_are_shelves() {
        let db = test_db();
        let (a, _, _) = seed_two_library_series(&db);
        assert_eq!(db.manga_category(a), 0);
        assert_eq!(db.library().iter().filter(|m| db.manga_category(m.id) == 0).count(), 2);

        let id = db.create_category("  Reading  ").unwrap();
        assert_eq!(db.categories(), vec![Category { id, name: "Reading".into(), sort_order: 0, hidden: false }]);
        assert!(db.create_category("reading ").is_err());
        assert!(db.create_category("   ").is_err());
        assert!(db.create_category(&"x".repeat(121)).is_err());
        db.set_manga_category(a, id);
        assert_eq!(db.manga_category(a), id);
        assert_eq!(db.library().iter().filter(|m| db.manga_category(m.id) == id).count(), 1);
        assert_eq!(db.library().iter().filter(|m| db.manga_category(m.id) == 0).count(), 1);

        db.rename_category(id, "In progress").unwrap();
        assert_eq!(db.categories()[0].name, "In progress");
        assert!(db.rename_category(id, "  ").is_err());

        let id2 = db.create_category("Finished").unwrap();
        db.move_category(id2, -1);
        assert_eq!(db.categories().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["Finished", "In progress"]);
        db.move_category(id2, 5);
        assert_eq!(db.categories().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["In progress", "Finished"]);

        db.delete_category(id);
        assert!(db.categories().iter().all(|c| c.id != id));
        assert_eq!(db.manga_category(a), 0);
        assert_eq!(db.library().iter().filter(|m| db.manga_category(m.id) == 0).count(), 2);
        assert_eq!(db.library().len(), 2);
    }

    #[test]
    fn kind_default_shelves_are_seeded_and_assigned() {
        let db = test_db();
        db.ensure_default_kind_shelves();
        let cats = db.categories();
        let names: Vec<&str> = cats.iter().map(|c| c.name.as_str()).collect();
        assert!(names.contains(&"Default Light Novels"), "{names:?}");
        assert!(names.contains(&"Default Anime"), "{names:?}");
        let novel_shelf = db.default_shelf_for_kind("novel").unwrap();
        let anime_shelf = db.default_shelf_for_kind("anime").unwrap();
        assert_ne!(novel_shelf, 0);
        assert_ne!(anime_shelf, 0);
        assert_ne!(novel_shelf, anime_shelf);

        // New library additions land on their kind's default shelf.
        let novel = db.upsert_manga("lnreader:foo", &MangaEntry { key: "n".into(), title: "Novel".into(), ..Default::default() }).unwrap();
        db.set_favorite(novel, true);
        assert_eq!(db.manga_category(novel), novel_shelf);
        let anime = db.upsert_manga("anime:jellyfin", &MangaEntry { key: "a".into(), title: "Anime".into(), ..Default::default() }).unwrap();
        db.set_favorite(anime, true);
        assert_eq!(db.manga_category(anime), anime_shelf);
        let manga = db.upsert_manga("mangadex", &MangaEntry { key: "m".into(), title: "Manga".into(), ..Default::default() }).unwrap();
        db.set_favorite(manga, true);
        assert_eq!(db.manga_category(manga), 0);

        // A series the user explicitly shelved elsewhere keeps its shelf.
        let custom = db.create_category("Reading").unwrap();
        db.set_manga_category(manga, custom);
        db.set_favorite(manga, false);
        db.set_favorite(manga, true);
        assert_eq!(db.manga_category(manga), custom);

        // Built-in kind shelves can't be renamed or deleted…
        assert!(db.rename_category(novel_shelf, "Renamed").is_err());
        db.delete_category(novel_shelf);
        assert!(db.categories().iter().any(|c| c.id == novel_shelf));

        // …and deleting a user shelf returns its series to the kind default.
        db.set_manga_category(anime, custom);
        db.delete_category(custom);
        assert_eq!(db.manga_category(anime), anime_shelf);
    }

    /// Regression: older builds created `anime_extensions` with `sources`
    /// (+`signature`) instead of `sources_json`. `Db::open`'s migration must
    /// bring such a table to the current shape so installs/reads work.
    #[test]
    fn anime_extensions_schema_drift_migrates() {
        let db = Db(Connection::open_in_memory().unwrap(), std::sync::OnceLock::new());
        db.0.execute_batch(
            "CREATE TABLE anime_extensions(pkg TEXT PRIMARY KEY, name TEXT, lang TEXT, version TEXT, code INTEGER DEFAULT 0, apk TEXT, signature TEXT, sources TEXT, repo_url TEXT, nsfw INTEGER DEFAULT 0, installed_at INTEGER DEFAULT 0);",
        )
        .unwrap();
        db.0.execute(
            "INSERT INTO anime_extensions(pkg,name,lang,version,code,apk,signature,sources,repo_url,nsfw) VALUES(?,?,?,?,?,?,?,?,?,?)",
            params![
                "eu.test.anime",
                "Test",
                "en",
                "1.0",
                5_i64,
                "test.apk",
                "",
                r#"[{"name":"Src","lang":"en","id":"123","baseUrl":""}]"#,
                "https://example.com/index.min.json",
                0_i64
            ],
        )
        .unwrap();
        // Re-open through the migration path on the same connection: run the
        // exact ALTER steps Db::open performs.
        let cols: Vec<String> = db
            .0
            .prepare("PRAGMA table_info(anime_extensions)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect();
        assert!(cols.iter().any(|n| n == "sources") && !cols.iter().any(|n| n == "sources_json"));
        db.0.execute("ALTER TABLE anime_extensions RENAME COLUMN sources TO sources_json", []).unwrap();
        let exts = db.anime_extensions();
        assert_eq!(exts.len(), 1);
        assert_eq!(exts[0].0, "eu.test.anime");
        assert!(exts[0].8.contains("Src"));
        // And new installs can write rows again.
        db.upsert_anime_extension("eu.test.two", "Two", "en", "1", 1, "two.apk", false, "https://example.com/index.min.json", "[]").unwrap();
        assert_eq!(db.anime_extensions().len(), 2);
    }

    #[test]
    fn auto_download_only_queues_chapters_seen_since_last_update() {
        let db = test_db();
        let (a, b, _) = seed_two_library_series(&db);
        // Opt-out: new series are included by default; opting out excludes one.
        assert!(db.manga_auto_download(a));
        assert!(db.manga_auto_download(b));
        db.set_manga_auto_download(b, false);
        assert!(!db.manga_auto_download(b));
        db.set_manga_auto_download(a, true);
        assert!(db.manga_auto_download(a));

        let chs: Vec<ChapterEntry> = (0..3)
            .rev()
            .map(|i| ChapterEntry { key: i.to_string(), name: format!("c{i}"), ..Default::default() })
            .collect();
        db.save_chapters(a, &chs).unwrap();
        // backfill stamp: everything seen so far counts as old for a `since` of now()
        assert!(db.new_chapters_since(a, crate::db::now()).is_empty());
        assert_eq!(db.new_chapters_since(a, 0).len(), 3);

        // a chapter that appears later is "new" relative to an earlier watermark
        let mut chs2 = chs.clone();
        chs2.insert(0, ChapterEntry { key: "3".into(), name: "c3".into(), ..Default::default() });
        let t0 = crate::db::now();
        std::thread::sleep(std::time::Duration::from_secs(1));
        db.save_chapters(a, &chs2).unwrap();
        let news = db.new_chapters_since(a, t0);
        assert_eq!(news.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["c3"]);

        db.set_manga_auto_download(a, false);
        assert!(!db.manga_auto_download(a));
    }

    #[test]
    fn library_keys_match_browse_results() {
        let db = test_db();
        let (a, b, _) = seed_two_library_series(&db);
        let keys = db.library_and_hidden_keys().0;
        assert!(keys.contains(&canonical_key("s", &db.manga(a).unwrap().title)));
        assert!(keys.contains(&canonical_key("s", &db.manga(b).unwrap().title)));
        // a series that is known but removed from the library stops matching
        db.set_favorite(b, false);
        let keys = db.library_and_hidden_keys().0;
        assert!(keys.contains(&canonical_key("s", &db.manga(a).unwrap().title)));
        assert!(!keys.contains(&canonical_key("s", &db.manga(b).unwrap().title)));
        // different source or unknown title never matches
        assert!(!keys.contains(&canonical_key("other", "A")));
        assert!(!keys.contains(&canonical_key("s", "Nope")));
        // normalisation matches the browse side (case + filename chars + whitespace)
        assert!(keys.contains(&canonical_key("S", "  a  ")));
        assert!(!keys.contains(&canonical_key("s", "A:"))); // ':' -> '_' on disk, so "A:" != "A"
    }

    #[test]
    fn hidden_series_are_excluded_everywhere_except_hidden_section() {
        let db = test_db();
        let (a, b, _) = seed_two_library_series(&db);
        assert!(!db.manga(a).unwrap().hidden);
        assert_eq!(db.library().len(), 2);
        assert_eq!(db.hidden_library().len(), 0);
        assert!(db.library_and_hidden_keys().0.contains(&canonical_key("s", &db.manga(a).unwrap().title)));

        db.set_hidden(a, true);
        assert!(db.manga(a).unwrap().hidden);
        assert!(db.manga(a).unwrap().favorite); // membership untouched
        assert!(db.manga(a).unwrap().hidden);
        // library() itself stays "all favourites" (shared with hidden_library());
        // the app filters hidden rows out of the visible library. History excludes them in SQL.
        assert_eq!(db.library().len(), 2);
        let visible: Vec<_> = db.library().into_iter().filter(|m| !m.hidden).collect();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, b);
        db.save_chapters(a, &[ChapterEntry { key: "h1".into(), name: "hc1".into(), ..Default::default() }]).unwrap();
        let hc = db.chapters(a);
        db.set_progress(hc[0].id, 1, true);
        assert!(db.history().iter().all(|h| h.manga_id != a));
        assert_eq!(db.hidden_library().len(), 1);
        assert_eq!(db.hidden_library()[0].id, a);
        assert!(!db.library_and_hidden_keys().0.contains(&canonical_key("s", &db.manga(a).unwrap().title)));
        assert!(db.library_and_hidden_keys().0.contains(&canonical_key("s", &db.manga(b).unwrap().title)));
        assert!(db.library_and_hidden_keys().1.contains(&canonical_key("s", &db.manga(a).unwrap().title)));

        db.set_hidden(a, false);
        assert_eq!(db.library().len(), 2);
        assert_eq!(db.hidden_library().len(), 0);

        // PIN: stored salted+hashed, verifies, wrong PINs/tampering fail
        assert!(!db.has_hidden_pin());
        db.set_hidden_pin("1234");
        assert!(db.has_hidden_pin());
        let stored = db.setting("hidden_pin").unwrap();
        assert!(stored.starts_with("v2:") && !stored.contains("1234"));
        assert!(db.verify_hidden_pin("1234"));
        assert!(!db.verify_hidden_pin("1235"));
        assert!(!db.verify_hidden_pin(""));
        db.set_hidden_pin("new-pass");
        assert!(db.verify_hidden_pin("new-pass"));
        assert!(!db.verify_hidden_pin("1234"));
        db.clear_hidden_pin();
        assert!(!db.has_hidden_pin());
        assert!(!db.verify_hidden_pin("new-pass"));
    }

    #[test]
    fn stats_and_recents_exclude_hidden() {
        let db = test_db();
        let (a, _, _) = seed_two_library_series(&db);
        db.save_chapters(a, &[ChapterEntry { key: "1".into(), name: "c1".into(), ..Default::default() }, ChapterEntry { key: "2".into(), name: "c2".into(), ..Default::default() }]).unwrap();
        let chs = db.chapters(a);
        db.set_progress(chs[0].id, 1, true);
        db.set_bookmark(chs[1].id, true);
        let s = db.stats();
        assert_eq!(s.series, 2);
        assert_eq!(s.chapters_read, 1);
        assert_eq!(s.chapters_total, 2);
        assert_eq!(s.bookmarks, 1);
        assert_eq!(s.unread, 1);
        let rec = db.recents(0);
        assert!(rec.iter().any(|r| r.kind == "continue" && r.manga_id == a));
        assert!(rec.iter().any(|r| r.kind == "added"));

        db.set_hidden(a, true);
        let s2 = db.stats();
        assert_eq!(s2.series, 1);
        assert_eq!(s2.chapters_read, 0);
        assert!(db.recents(0).iter().all(|r| r.manga_id != a));
    }

    #[test]
    fn hidden_partition_shelves_recents_and_stats_are_separate() {
        let db = test_db();
        let (a, b, _) = seed_two_library_series(&db);
        // Same shelf name may exist once per partition.
        let main_cat = db.create_category("Reading").unwrap();
        let hidden_cat = db.create_category_scoped("Reading", true).unwrap();
        assert_ne!(main_cat, hidden_cat);
        assert!(db.create_category_scoped("reading", true).is_err());
        assert!(db.categories_in(false).iter().any(|c| c.id == main_cat && !c.hidden));
        assert!(db.categories_in(true).iter().any(|c| c.id == hidden_cat && c.hidden));
        // A series moves partitions shelf-by-same-name.
        db.set_manga_category(a, main_cat);
        let target = db.partition_category_for(a, true);
        assert_eq!(target, hidden_cat);
        db.move_to_partition(a, true, target);
        let m = db.manga(a).unwrap();
        assert!(m.hidden && db.manga_category(a) == hidden_cat);
        // Recents + stats follow the partition.
        db.save_chapters(a, &[ChapterEntry { key: "h1".into(), name: "hc1".into(), ..Default::default() }]).unwrap();
        let hchs = db.chapters(a);
        db.set_progress(hchs[0].id, 1, true);
        assert!(db.recents_scoped(0, false).iter().all(|r| r.manga_id != a));
        assert!(db.recents_scoped(0, true).iter().any(|r| r.manga_id == a));
        assert!(db.history_scoped(true).iter().any(|r| r.manga_id == a));
        assert!(db.history_scoped(false).iter().all(|r| r.manga_id != a));
        assert_eq!(db.stats_scoped(true).series, 1);
        assert_eq!(db.stats_scoped(false).series, 1);
        // Deleting a Hidden shelf falls back inside Hidden (shelf 0 for manga), never to main.
        db.delete_category(hidden_cat);
        assert_eq!(db.manga_category(a), 0);
        assert!(db.manga(a).unwrap().hidden);
        // Scoped upsert inserts a NEW Hidden row instead of reusing the main
        // canonical row for the same source+title (different source key).
        let e = MangaEntry { key: "hk".into(), title: "Hidden Twin".into(), ..Default::default() };
        let main_id = db.upsert_manga_scoped("s", &e, false).unwrap();
        let e2 = MangaEntry { key: "hk2".into(), title: "Hidden Twin".into(), ..Default::default() };
        let hid_id = db.upsert_manga_scoped("s", &e2, true).unwrap();
        assert_ne!(main_id, hid_id);
        assert!(!db.manga(main_id).unwrap().hidden && db.manga(hid_id).unwrap().hidden);
        assert_eq!(db.upsert_manga_scoped("s", &e2, true).unwrap(), hid_id);
        // Same (source,key) across partitions (different title, no Hidden
        // twin): returns the existing row WITHOUT flipping its partition.
        let e3 = MangaEntry { key: "hk".into(), title: "Other Title".into(), ..Default::default() };
        assert_eq!(db.upsert_manga_scoped("s", &e3, true).unwrap(), main_id);
        assert!(!db.manga(main_id).unwrap().hidden);
        // Source/extension partition marks round-trip.
        db.set_source_partition("tachidesk:1", "eu.x", true);
        assert!(db.hidden_source_ids().contains("tachidesk:1"));
        db.set_extension_partition("eu.x", "comics", true);
        assert!(db.hidden_extension_pkgs("comics").contains("eu.x"));
        db.set_extension_partition("eu.x", "comics", false);
        assert!(db.hidden_extension_pkgs("comics").is_empty());
        assert!(db.hidden_source_ids().is_empty());
        let _ = b;
    }

    #[test]
    fn manual_library_order_persists() {
        let db = test_db();
        let (a, b, _) = seed_two_library_series(&db);
        assert!(db.library().iter().all(|m| m.lib_order == 0));
        db.set_library_order(&[b, a]);
        let lib = db.library();
        let by_id = |id: i64| lib.iter().find(|m| m.id == id).unwrap().lib_order;
        assert_eq!(by_id(b), 1);
        assert_eq!(by_id(a), 2);
        db.set_library_order(&[a]);
        assert_eq!(db.library().iter().find(|m| m.id == a).unwrap().lib_order, 1);
    }

    #[test]
    fn tracker_links_roundtrip() {
        let db = test_db();
        db.0.execute_batch("CREATE TABLE tracker_link(manga_id INTEGER NOT NULL REFERENCES manga(id) ON DELETE CASCADE, service TEXT NOT NULL, remote_id TEXT NOT NULL, remote_title TEXT DEFAULT '', PRIMARY KEY(manga_id, service));").unwrap();
        let (a, _, _) = seed_two_library_series(&db);
        assert!(db.tracker_link(a, "anilist").is_none());
        db.set_tracker_token("anilist", "  abc  ");
        assert_eq!(db.tracker_token("anilist").as_deref(), Some("abc"));
        db.set_tracker_link(a, "anilist", "123", "Frieren");
        assert_eq!(db.tracker_link(a, "anilist"), Some(("123".into(), "Frieren".into())));
        db.set_tracker_link(a, "anilist", "456", "Frieren (fixed)"); // re-link replaces
        assert_eq!(db.tracker_link(a, "anilist").map(|x| x.0), Some("456".into()));
        db.save_chapters(a, &[ChapterEntry { key: "1".into(), name: "c1".into(), ..Default::default() }, ChapterEntry { key: "2".into(), name: "c2".into(), ..Default::default() }]).unwrap();
        let chs = db.chapters(a);
        db.set_progress(chs[0].id, 1, true);
        assert_eq!(db.read_chapter_count(a), 1);
        // (no unlink API — links are only cleared by deleting the series row)
        db.0.execute("DELETE FROM tracker_link WHERE manga_id=? AND service=?", rusqlite::params![a, "anilist"]).unwrap();
        assert!(db.tracker_link(a, "anilist").is_none());
        db.set_tracker_token("anilist", "   ");
        assert!(db.tracker_token("anilist").is_none());
    }

    #[test]
    fn migration_moves_series_and_progress() {
        let db = test_db();
        db.0.execute_batch("CREATE TABLE tracker_link(manga_id INTEGER NOT NULL REFERENCES manga(id) ON DELETE CASCADE, service TEXT NOT NULL, remote_id TEXT NOT NULL, remote_title TEXT DEFAULT '', PRIMARY KEY(manga_id, service));").unwrap();
        let (a, _, _) = seed_two_library_series(&db);
        let cat = db.create_category("Reading").unwrap();
        db.set_manga_category(a, cat);
        db.set_manga_auto_download(a, true);
        db.save_chapters(a, &[
            ChapterEntry { key: "o3".into(), name: "Chapter 3".into(), ..Default::default() },
            ChapterEntry { key: "o2".into(), name: "Chapter 2".into(), ..Default::default() },
            ChapterEntry { key: "o1".into(), name: "Chapter 1".into(), ..Default::default() },
        ]).unwrap();
        let old_chs = db.chapters(a);
        db.set_progress(old_chs[0].id, 2, true); // Chapter 3 read
        db.set_bookmark(old_chs[2].id, true); // Chapter 1 bookmarked
        db.set_manga_reader(a, "webtoon", false, true);
        db.set_tracker_link(a, "anilist", "42", "Frieren");
        let snapshot = db.chapters(a);

        let new_id = db.migrate_manga(a, "mangadex", "newkey").unwrap();
        assert_ne!(new_id, a);
        assert!(db.manga(a).is_none());
        let m = db.manga(new_id).unwrap();
        assert_eq!((m.source.as_str(), m.key.as_str()), ("mangadex", "newkey"));
        assert!(m.favorite);
        assert_eq!(db.manga_category(new_id), cat);
        assert!(db.manga_auto_download(new_id));
        assert_eq!(db.manga_reader(new_id), Some(("webtoon".into(), false, true)));
        assert_eq!(db.tracker_link(new_id, "anilist").map(|x| x.0), Some("42".into()));

        // destination source's chapter list (different keys/names for the same numbers)
        db.save_chapters(new_id, &[
            ChapterEntry { key: "n3".into(), name: "Ch. 3".into(), ..Default::default() },
            ChapterEntry { key: "n2".into(), name: "Ch. 2".into(), ..Default::default() },
            ChapterEntry { key: "n1".into(), name: "Ch. 1".into(), ..Default::default() },
        ]).unwrap();
        let new_chs = db.chapters(new_id);
        db.apply_migration_progress(new_id, &snapshot, &new_chs);
        let after = db.chapters(new_id);
        let by_name = |n: &str| after.iter().find(|c| c.name == n).unwrap();
        assert!(by_name("Ch. 3").read);
        assert!(!by_name("Ch. 2").read);
        assert!(by_name("Ch. 1").bookmark);
        assert_eq!(db.read_chapter_count(new_id), 1);
        assert_eq!(db.library().len(), 2); // a migrated + b untouched
    }

    #[test]
    fn all_manga_includes_non_library_series() {
        // The downloads import favourites series from this list, so it must include
        // series that are known (opened once) but not in the library yet.
        let db = Db(Connection::open_in_memory().unwrap(), std::sync::OnceLock::new());
        db.0.execute_batch("CREATE TABLE manga(id INTEGER PRIMARY KEY, source TEXT NOT NULL, key TEXT NOT NULL, title TEXT NOT NULL, cover TEXT, description TEXT DEFAULT '', author TEXT DEFAULT '', artist TEXT DEFAULT '', genres TEXT DEFAULT '', status TEXT DEFAULT '', favorite INTEGER DEFAULT 0, added_at INTEGER DEFAULT 0, UNIQUE(source,key));").unwrap();
        let a = db.upsert_manga("mangadex", &MangaEntry { key: "a".into(), title: "A".into(), ..Default::default() }).unwrap();
        let b = db.upsert_manga("mangadex", &MangaEntry { key: "b".into(), title: "B".into(), ..Default::default() }).unwrap();
        db.set_favorite(b, true);
        let all = db.all_manga();
        assert_eq!(all.len(), 2);
        assert!(all.iter().any(|m| m.id == a && !m.favorite));
        assert!(all.iter().any(|m| m.id == b && m.favorite));
        // library() joins chapter counts, so this minimal schema needs the chapter table
        db.0.execute_batch("CREATE TABLE chapter(id INTEGER PRIMARY KEY, manga_id INTEGER NOT NULL REFERENCES manga(id) ON DELETE CASCADE, key TEXT NOT NULL, name TEXT NOT NULL, number REAL DEFAULT -1, scanlator TEXT DEFAULT '', date INTEGER DEFAULT 0, ord INTEGER DEFAULT 0, read INTEGER DEFAULT 0, last_page INTEGER DEFAULT 0, read_at INTEGER DEFAULT 0, bookmark INTEGER DEFAULT 0, UNIQUE(manga_id,key));").unwrap();
        assert_eq!(db.library().len(), 1); // only the favourite shows in the library
    }

    /// Legacy anime rows saved oldest-first invert newest-first
    /// assumptions (mark-previous marked NEWER episodes). The repair
    /// flips ord so chapters() returns newest-first; manga rows and
    /// already-descending anime series are untouched.
    #[test]
    fn repair_ascending_anime_order_flips_to_newest_first() {
        let db = test_db();
        let a = db.upsert_manga("anime:4383278740715532790", &MangaEntry { key: "24".into(), title: "Slime S4".into(), ..Default::default() }).unwrap();
        // Saved ascending (Ep1..Ep3 at ord 0..2), as legacy builds did.
        db.save_chapters(a, &[
            ChapterEntry { key: "1".into(), name: "Episode 1".into(), number: 1.0, ..Default::default() },
            ChapterEntry { key: "2".into(), name: "Episode 2".into(), number: 2.0, ..Default::default() },
            ChapterEntry { key: "3".into(), name: "Episode 3".into(), number: 3.0, ..Default::default() },
        ]).unwrap();
        assert_eq!(db.chapters(a).iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["Episode 1", "Episode 2", "Episode 3"]);
        db.repair_ascending_anime_order();
        assert_eq!(db.chapters(a).iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["Episode 3", "Episode 2", "Episode 1"]);
        // Idempotent: a second pass leaves the descending order alone.
        db.repair_ascending_anime_order();
        assert_eq!(db.chapters(a).iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["Episode 3", "Episode 2", "Episode 1"]);
        // Manga rows keep source order even when ascending by number.
        let m = db.upsert_manga("mangadex", &MangaEntry { key: "k".into(), title: "Some Manga".into(), ..Default::default() }).unwrap();
        db.save_chapters(m, &[
            ChapterEntry { key: "a".into(), name: "Ch. 1".into(), number: 1.0, ..Default::default() },
            ChapterEntry { key: "b".into(), name: "Ch. 2".into(), number: 2.0, ..Default::default() },
        ]).unwrap();
        db.repair_ascending_anime_order();
        assert_eq!(db.chapters(m).iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["Ch. 1", "Ch. 2"]);
    }

    /// Todo.md #1: older builds saved anime chapter rows keyed by the episode
    /// URL (opaque base64); current sources return the fork's numeric episode
    /// id. Refreshing must adopt the legacy rows in place (keeping read
    /// state/bookmarks) and merge duplicates, not strand + duplicate them.
    #[test]
    fn save_chapters_rekeys_legacy_url_keys_and_merges_duplicates() {
        let db = test_db();
        // Anime-only heal: seed an anime series explicitly.
        let a = db.upsert_manga("anime:4383278740715532790", &MangaEntry { key: "2".into(), title: "One Piece".into(), ..Default::default() }).unwrap();
        // Legacy generation: URL keys AND full episode titles (the real-world
        // shape — current rows use short names, so name matching alone fails).
        db.save_chapters(a, &[
            ChapterEntry { key: "bGVnYWN5LTE=".into(), name: "Episode 2: The Grand Line".into(), number: 2.0, ..Default::default() },
            ChapterEntry { key: "bGVnYWN5LTA=".into(), name: "Episode 1: I'm Luffy!".into(), number: 1.0, ..Default::default() },
        ]).unwrap();
        let legacy = db.chapters(a);
        assert_eq!(legacy.len(), 2);
        db.set_progress(legacy[0].id, 5, true); // Episode 2 read on the legacy row
        db.set_bookmark(legacy[1].id, true); // Episode 1 bookmarked on the legacy row

        // New generation: numeric server ids, short names.
        db.save_chapters(a, &[
            ChapterEntry { key: "77".into(), name: "Episode 2".into(), number: 2.0, ..Default::default() },
            ChapterEntry { key: "78".into(), name: "Episode 1".into(), number: 1.0, ..Default::default() },
        ]).unwrap();
        let after = db.chapters(a);
        assert_eq!(after.len(), 2, "each episode exactly once after re-key: {:?}", after.iter().map(|c| (&c.key, &c.name)).collect::<Vec<_>>());
        let ep2 = after.iter().find(|c| c.name == "Episode 2").unwrap();
        let ep1 = after.iter().find(|c| c.name == "Episode 1").unwrap();
        assert_eq!(ep2.key, "77");
        assert!(ep2.read, "read state adopted from the legacy row");
        assert_eq!(ep1.key, "78");
        assert!(ep1.bookmark, "bookmark adopted from the legacy row");

        // Startup heal path (no network fetch): seed a fresh legacy+numeric
        // duplicate pair directly, heal, and expect one survivor per episode.
        db.0.execute(
            "INSERT INTO chapter(manga_id,key,name,number) VALUES(?,?,?,?)",
            params![a, "bGVnYWN5LTM=", "Episode 3: Full Title Here", 3.0],
        ).unwrap();
        db.0.execute(
            "INSERT INTO chapter(manga_id,key,name,number) VALUES(?,?,?,?)",
            params![a, "79", "Episode 3", 3.0],
        ).unwrap();
        db.heal_legacy_chapter_keys();
        let healed = db.chapters(a);
        assert_eq!(healed.len(), 3, "startup heal collapses duplicates: {:?}", healed.iter().map(|c| (&c.key, &c.name)).collect::<Vec<_>>());
        assert!(healed.iter().any(|c| c.key == "79" && c.name == "Episode 3"));
    }

    /// Todo.md #1 (manga): sources of every kind re-issue chapter keys
    /// (Suwayomi refresh), stranding duplicate rows under the old key.
    /// `save_chapters` must adopt the existing row in place and dedupe
    /// the incoming list; the startup heal collapses leftovers.
    #[test]
    fn save_chapters_adopts_rekeyed_rows_and_heal_collapses() {
        let db = test_db();
        let a = db.upsert_manga("mangadex", &MangaEntry { key: "k".into(), title: "Kagurabachi".into(), ..Default::default() }).unwrap();
        db.save_chapters(a, &[
            ChapterEntry { key: "uuid-old-2".into(), name: "Ch. 2".into(), number: 2.0, scanlator: "TCB".into(), ..Default::default() },
            ChapterEntry { key: "uuid-old-1".into(), name: "Ch. 1".into(), number: 1.0, scanlator: "TCB".into(), ..Default::default() },
        ]).unwrap();
        let before = db.chapters(a);
        db.set_progress(before[0].id, 3, true); // Ch. 2 read on the old row
        // Source re-issues keys (and repeats Ch. 2 from a second group feed
        // with a differing name suffix we keep distinct via scanlator):
        db.save_chapters(a, &[
            ChapterEntry { key: "uuid-new-2".into(), name: "Ch. 2".into(), number: 2.0, scanlator: "TCB".into(), ..Default::default() },
            ChapterEntry { key: "uuid-new-1".into(), name: "Ch. 1".into(), number: 1.0, scanlator: "TCB".into(), ..Default::default() },
            ChapterEntry { key: "uuid-new-2b".into(), name: "Ch. 2".into(), number: 2.0, scanlator: "Other".into(), ..Default::default() },
        ]).unwrap();
        let after = db.chapters(a);
        assert_eq!(after.len(), 3, "adopted rekeys + distinct scanlator twin: {:?}", after.iter().map(|c| (&c.key, &c.name, &c.scanlator)).collect::<Vec<_>>());
        let ch2 = after.iter().find(|c| c.key == "uuid-new-2").unwrap();
        assert!(ch2.read && ch2.last_page == 3, "read state carried onto the rekeyed row");

        // Startup heal: raw duplicate pair (same name+scanlator, new key)
        // seeded directly collapses, folding state into the survivor.
        db.0.execute(
            "INSERT INTO chapter(manga_id,key,name,number,scanlator,read,bookmark,last_page) VALUES(?,?,?,?,?,?,?,?)",
            params![a, "uuid-dup-1", "Ch. 1", 1.0, "TCB", 1, 0, 7],
        ).unwrap();
        db.heal_duplicate_chapters();
        let healed = db.chapters(a);
        assert_eq!(healed.len(), 3, "heal collapses the duplicate pair: {:?}", healed.iter().map(|c| (&c.key, &c.name)).collect::<Vec<_>>());
        let ch1 = healed.iter().find(|c| c.name == "Ch. 1" && c.scanlator == "TCB").unwrap();
        assert!(ch1.read && ch1.last_page == 7, "heal folds max state into the survivor");
    }

}
