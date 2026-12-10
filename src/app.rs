use crate::covers;
use crate::downloads::{self, Progress};
use crate::db::{canonical_key, Category, Chapter, Db, HistoryRow, LibManga, Manga};
use crate::source::mangadex::MangaDex;
use crate::server::{self, ServerManager, Status as SrvStatus};
use crate::source::suwayomi::{self, ExtInfo, StoreInfo, Suwayomi};
use crate::source::{fmt_date, Listing, MangaEntry, Source, SourceInfo, ChapterEntry};
use anyhow::Result;
use egui::{pos2, vec2, Color32, ColorImage, Key, Rect, RichText, Sense, TextureHandle};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::Ordering as AO;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

const MAX_INFLIGHT: usize = 6;
const CARD_W: f32 = 150.0;
const CARD_H: f32 = 215.0;

enum Msg {
    Sources(Result<Vec<SourceInfo>>),
    // Background downloads-import progress: (done folders, total folders, current folder label)
    ImportProgress(usize, usize, String),
    // Downloads import finished: (folders found, series added to the library, unresolved folder titles)
    ImportDone(usize, Vec<String>, Vec<String>),
    Exts(Result<Vec<ExtInfo>>),
    ExtDone(String, Result<()>),
    List(u64, Result<Listing>),
    Details(i64, Result<MangaEntry>),
    Chapters(i64, Result<Vec<ChapterEntry>>),
    Updated(i64, Result<Vec<ChapterEntry>>),
    Pages(i64, Result<Vec<String>>),
    Img(String, Result<ColorImage>),
    DlDone(u64, Result<()>),
    MetaRefreshed(i64, bool, Result<(MangaEntry, bool)>), // id, part of a library-wide refresh, (details, cover re-downloaded)
    StoreReady(Result<()>),
    TrackerSearch(String, String, Result<Vec<crate::trackers::Hit>>), // service, query, hits
    TrackerWhoami(String, Result<String>),                            // service, username
    TrackerPushed(String, Result<crate::trackers::Progress>),         // service, remote progress after push
    BackupDone(String, Result<String>),                               // "export"|"restore", summary
    MigrateSearch(String, String, Result<Vec<MangaEntry>>),           // source id, query, hits
    MigrateChapters(i64, Vec<Chapter>, Result<Vec<ChapterEntry>>),    // new manga id, old chapters snapshot, fetched chapters
    UpdateChecked(Result<Option<crate::updates::ReleaseInfo>>),       // Some(release) = newer available
    GlobalSearchHit(String, Vec<MangaEntry>),                         // (source name, entries) from one source
    Stores(Result<Vec<StoreInfo>>),
    StoreDone(Result<()>),
}

enum Img {
    Loading,
    Ready(TextureHandle),
    Failed,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, Hash)]
enum ThemePref { System, Dark, Light }

#[derive(Debug, PartialEq, Eq, Clone, Copy, Hash)]
enum Tab { Library, History, Browse, Downloads, Settings, Hidden, Recents, Stats }

impl Tab {
    const ALL: [Tab; 8] = [Tab::Library, Tab::Recents, Tab::History, Tab::Browse, Tab::Downloads, Tab::Stats, Tab::Hidden, Tab::Settings];

    /// Stable key used in the persisted `nav_order`/`nav_hidden` settings.
    fn key(self) -> &'static str {
        match self {
            Tab::Library => "library",
            Tab::History => "history",
            Tab::Browse => "browse",
            Tab::Downloads => "downloads",
            Tab::Settings => "settings",
            Tab::Hidden => "hidden",
            Tab::Recents => "recents",
            Tab::Stats => "stats",
        }
    }

    fn from_key(s: &str) -> Option<Tab> {
        Tab::ALL.iter().copied().find(|t| t.key() == s)
    }

    /// Sidebar label, icon included.
    fn label(self) -> &'static str {
        match self {
            Tab::Library => "📚 Library",
            Tab::History => "🕘 History",
            Tab::Browse => "🧭 Browse",
            Tab::Downloads => "⬇ Downloads",
            Tab::Settings => "⚙ Settings",
            Tab::Hidden => "🔒 Hidden",
            Tab::Recents => "🕐 Recents",
            Tab::Stats => "📊 Stats",
        }
    }

    /// Settings can never be hidden: it is the only way back to re-enable the others.
    fn hideable(self) -> bool {
        self != Tab::Settings && self != Tab::Hidden
    }
}

/// Parses the persisted sidebar settings into a full order (every tab exactly once)
/// and the set of hidden tabs. Unknown, duplicate or missing entries are tolerated
/// (missing tabs are appended in the default order); Settings is never hidden.
fn parse_nav_order(order: Option<&str>, hidden: Option<&str>) -> (Vec<Tab>, HashSet<Tab>) {
    let mut ord: Vec<Tab> = vec![];
    if let Some(s) = order {
        for part in s.split(',') {
            if let Some(t) = Tab::from_key(part.trim()) {
                if !ord.contains(&t) {
                    ord.push(t);
                }
            }
        }
    }
    for t in Tab::ALL {
        if !ord.contains(&t) {
            ord.push(t);
        }
    }
    let mut hid: HashSet<Tab> = HashSet::new();
    if let Some(s) = hidden {
        for part in s.split(',') {
            if let Some(t) = Tab::from_key(part.trim()) {
                if t.hideable() {
                    hid.insert(t);
                }
            }
        }
    }
    (ord, hid)
}

fn encode_nav_order(order: &[Tab]) -> String {
    order.iter().map(|t| t.key()).collect::<Vec<_>>().join(",")
}

fn encode_nav_hidden(hidden: &HashSet<Tab>) -> String {
    // default order, so the stored value is stable regardless of HashSet iteration order
    Tab::ALL.iter().filter(|t| hidden.contains(t)).map(|t| t.key()).collect::<Vec<_>>().join(",")
}

/// Tabs shown in the sidebar, in sidebar order.
fn visible_tabs(order: &[Tab], hidden: &HashSet<Tab>) -> Vec<Tab> {
    order.iter().copied().filter(|t| !hidden.contains(t)).collect()
}

/// First visible tab (Settings is always visible, so this always finds one).
fn first_visible_tab(order: &[Tab], hidden: &HashSet<Tab>) -> Tab {
    visible_tabs(order, hidden).into_iter().next().unwrap_or(Tab::Settings)
}
#[derive(PartialEq, Clone, Copy)]
enum BrowseTab { Sources, Extensions }
#[derive(PartialEq, Clone, Copy)]
enum Mode { Popular, Latest, Search }
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Sort { Title, LastRead, LatestChapter, Unread, TotalChapters, Added, DateFetched, DragAndDrop }

impl Sort {
    fn label(self) -> &'static str {
        match self {
            Sort::Title => "Title",
            Sort::LastRead => "Last read",
            Sort::LatestChapter => "Latest chapter",
            Sort::Unread => "Unread",
            Sort::TotalChapters => "Total chapters",
            Sort::Added => "Date added",
            Sort::DateFetched => "Date fetched",
            Sort::DragAndDrop => "Drag & drop",
        }
    }
    fn key(self) -> &'static str {
        match self {
            Sort::Title => "title",
            Sort::LastRead => "last_read",
            Sort::LatestChapter => "latest_chapter",
            Sort::Unread => "unread",
            Sort::TotalChapters => "total_chapters",
            Sort::Added => "date_added",
            Sort::DateFetched => "date_fetched",
            Sort::DragAndDrop => "drag_and_drop",
        }
    }
    fn from_key(s: &str) -> Option<Sort> {
        Some(match s {
            "title" | "alphabetical" => Sort::Title,
            "last_read" => Sort::LastRead,
            "latest_chapter" | "last_manga_update" => Sort::LatestChapter,
            "unread" | "unread_count" => Sort::Unread,
            "total_chapters" => Sort::TotalChapters,
            "date_added" => Sort::Added,
            "date_fetched" | "chapter_fetch_date" => Sort::DateFetched,
            "drag_and_drop" => Sort::DragAndDrop,
            _ => return None,
        })
    }
    /// J2K's default direction: these four start descending; the rest ascending.
    fn default_ascending(self) -> bool {
        !matches!(self, Sort::LastRead | Sort::LatestChapter | Sort::Added | Sort::DateFetched)
    }
    fn allows_direction(self) -> bool {
        self != Sort::DragAndDrop
    }
}

/// J2K-style comparator: primary field, then alphabetical title as the stable
/// tie-breaker. Zero unread rows follow J2K's special placement relative to
/// the selected direction.
fn compare_lib(a: &LibManga, b: &LibManga, sort: Sort, ascending: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    // Direction model (J2K): ascending = natural field order; descending inverts it.
    // J2K's base comparators for LastRead/LatestChapter/DateAdded/DateFetched are
    // already newest-first, so encoding them as natural `a.cmp(b)` here and letting
    // `ascending` invert would double-flip. Instead every arm below is written in
    // *ascending* terms (smallest first) and the toggle does the rest; Unread is
    // special-cased exactly like J2K (zero-unread rows pin to the end/far side).
    let primary = match sort {
        Sort::Title => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
        Sort::LastRead => a.last_read.cmp(&b.last_read),
        Sort::LatestChapter => a.latest_chapter.cmp(&b.latest_chapter),
        Sort::Unread => {
            // Zero-unread rows always sort last, in both directions (J2K pins
            // them to the far end); direction only orders the rows with unread > 0.
            if a.unread == b.unread {
                Ordering::Equal
            } else if a.unread == 0 {
                Ordering::Greater
            } else if b.unread == 0 {
                Ordering::Less
            } else if ascending {
                a.unread.cmp(&b.unread)
            } else {
                b.unread.cmp(&a.unread)
            }
        }
        Sort::TotalChapters => a.total.cmp(&b.total),
        Sort::Added => a.added.cmp(&b.added),
        Sort::DateFetched => a.date_fetched.cmp(&b.date_fetched),
        Sort::DragAndDrop => {
            // Manual order: placed series (lib_order > 0) first by position;
            // never-placed series seed after them, title-ordered, so a new
            // library starts alphabetical until the user drags cards around.
            match (a.lib_order > 0, b.lib_order > 0) {
                (true, true) => a.lib_order.cmp(&b.lib_order),
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                (false, false) => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
            }
        }
    };
    if sort == Sort::DragAndDrop {
        return primary;
    }
    // For Unread the direction is already baked into the arm above (including
    // the pinned-zero placement), so don't invert it again.
    let directed = if sort == Sort::Unread || ascending { primary } else { primary.reverse() };
    if directed != Ordering::Equal {
        directed
    } else {
        a.title.to_lowercase().cmp(&b.title.to_lowercase()).then_with(|| a.id.cmp(&b.id))
    }
}

fn sort_library(items: &mut [LibManga], sort: Sort, ascending: bool) {
    items.sort_by(|a, b| compare_lib(a, b, sort, ascending));
}
#[derive(PartialEq, Clone, Copy)]
enum Screen { Main, Manga, Reader }
#[derive(PartialEq, Clone, Copy)]
enum ReadMode { Paged, Webtoon }

enum DlState { Queued, Running, Failed(String) }

struct DlJob {
    id: u64,
    chapter_id: i64,
    manga_title: String,
    chapter_name: String,
    src: Arc<dyn Source>,
    mkey: String,
    ckey: String,
    mdir: PathBuf,
    dirname: String,
    cbz: bool,
    prog: Arc<Progress>,
    state: DlState,
}

struct Reader {
    chapters: Vec<Chapter>, // newest first
    idx: usize,
    pages: Vec<String>,
    loading: bool,
    error: Option<String>,
    page: usize,
    start_page: usize,
    mode: ReadMode,
    rtl: bool,
    dual: bool,
    custom: bool, // has per-series overrides
    last_visible: usize,
    scroll_to: Option<usize>,
}

pub struct App {
    db: Db,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ctx: egui::Context,
    cover_retry_after: HashMap<String, std::time::Instant>,
    heal_started: bool,
    tab: Tab,
    screen: Screen,
    toast: String,
    // library
    lib: Vec<LibManga>,
    cats: Vec<Category>,
    lib_cat: i64, // shelf filter: -1 = all shelves, 0 = Uncategorised, >0 = category id
    new_cat: String,
    show_cats: bool,
    cat_rename: Option<(i64, String)>,
    cat_confirm_delete: Option<i64>,
    lib_query: String,
    sort: Sort,
    sort_ascending: bool,
    only_unread: bool,
    updating: usize,
    history: Vec<HistoryRow>,
    // browse
    browse_tab: BrowseTab,
    sources: Vec<SourceInfo>,
    sources_loading: bool,
    source_filter: String,
    exts: Vec<ExtInfo>,
    exts_loading: bool,
    ext_filter: String,
    ext_busy: Vec<String>,
    cur_source: Option<SourceInfo>,
    mode: Mode,
    query: String,
    page: u32,
    results: Vec<MangaEntry>,
    has_next: bool,
    list_loading: bool,
    list_req: u64,
    list_err: Option<String>,
    // manga screen
    manga: Option<Manga>,
    mchapters: Vec<Chapter>,
    ch_bookmarked_only: bool,
    manga_loading: bool,
    back_to: Screen,
    // reader
    reader: Option<Reader>,
    // images
    images: HashMap<String, (Img, bool)>,
    inflight: usize,
    queue: VecDeque<(String, bool)>,
    // settings
    server: String,
    default_mode: ReadMode,
    default_rtl: bool,
    default_dual: bool,
    // metadata refresh
    meta_pending: usize,
    meta_total: usize,
    meta_failed: usize,
    // extension server
    srv: ServerManager,
    manage_server: bool,
    last_srv: SrvStatus,
    stores: Vec<StoreInfo>,
    store_input: String,
    src_lang: String,
    // trackers
    tracker_tokens: HashMap<String, String>,
    tracker_service: String,
    tracker_open: bool,
    tracker_manga_id: i64,
    tracker_query: String,
    tracker_hits: Vec<crate::trackers::Hit>,
    tracker_loading: bool,
    tracker_status: HashMap<i64, HashMap<String, crate::trackers::Progress>>,
    // migration
    migrate_open: bool,
    migrate_from: i64,
    migrate_source: String,
    migrate_query: String,
    migrate_hits: Vec<MangaEntry>,
    migrate_loading: bool,
    update_checking: bool,
    update_info: Option<crate::updates::ReleaseInfo>,
    // meta search prompt: term clicked from the manga page's author/artist/genres
    meta_search: Option<(String, String)>, // (term, source id of the open manga)
    // hidden section: unlocked is memory-only, so closing the app re-locks it every time
    hidden_unlocked: bool,
    hidden_pin_input: String,
    hidden_confirm: String,
    hidden_error: String,
    hidden_items: Vec<LibManga>,
    hidden_pin_current: String,
    hidden_pin_new: String,
    hidden_pin_confirm: String,
    hidden_pin_msg: String,
    theme: ThemePref,
    schedule_hours: i64, // 0 = off; library auto-update interval
    last_auto_update: i64,
    last_update_check: i64,
    check_updates_on_start: bool,
    undo_remove: Option<(i64, bool)>, // (manga id, delete_downloads_was_chosen)
    global_search_open: bool,
    global_query: String,
    global_results: Vec<(String, MangaEntry)>, // (source name, entry)
    global_loading: bool,
    global_pending: usize,
    // sidebar (nav_order: sidebar order; nav_hidden: tabs hidden from the sidebar)
    nav_order: Vec<Tab>,
    nav_hidden: HashSet<Tab>,
    // downloads
    dl_dir: String,
    auto_download: bool,
    import_progress: Option<(usize, usize, String)>, // (done, total, current label) while importing
    dl_cbz: bool,
    auto_dl_unread_only: bool,
    dl_queue: Vec<DlJob>,
    dl_running: bool,
    dl_paused: bool,
    dl_next_id: u64,
    downloaded: HashSet<i64>,
}

/// Default downloads folder: `<Documents>/TachiyomiJ2K/downloads`. On Windows, Documents
/// is often redirected (e.g. OneDrive) and `dirs::document_dir()` doesn't see it, so also
/// probe the OneDrive known-folder locations and prefer whichever actually contains a
/// downloaded series tree.
fn default_downloads_dir() -> PathBuf {
    let mut candidates: Vec<PathBuf> = vec![];
    if let Some(d) = dirs::document_dir() {
        candidates.push(d.join("TachiyomiJ2K").join("downloads"));
    }
    if let Ok(od) = std::env::var("OneDrive") {
        candidates.push(PathBuf::from(od).join("Documents").join("TachiyomiJ2K").join("downloads"));
    }
    if let Some(h) = dirs::home_dir() {
        candidates.push(h.join("OneDrive").join("Documents").join("TachiyomiJ2K").join("downloads"));
    }
    for c in &candidates {
        if crate::downloads::scan_downloaded_series(c).iter().any(|s| s.chapters > 0) {
            return c.clone();
        }
    }
    candidates.into_iter().next().unwrap_or_else(|| PathBuf::from(".").join("TachiyomiJ2K").join("downloads"))
}

fn setup_fonts(ctx: &egui::Context) {
    let paths = [
        "C:\\Windows\\Fonts\\YuGothM.ttc", "C:\\Windows\\Fonts\\msyh.ttc", "C:\\Windows\\Fonts\\malgun.ttf",
        "/System/Library/Fonts/PingFang.ttc", "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    ];
    for p in paths {
        if let Ok(bytes) = std::fs::read(p) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert("cjk".into(), egui::FontData::from_owned(bytes));
            for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts.families.get_mut(&fam).unwrap().push("cjk".into());
            }
            ctx.set_fonts(fonts);
            break;
        }
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);
        crate::apply_theme(&cc.egui_ctx, &Db::open().map(|db| db.setting("theme")).ok().flatten().unwrap_or_default());
        let db = Db::open().expect("open database");
        let (tx, rx) = channel();
        let server = db.setting("server").unwrap_or_else(|| "http://127.0.0.1:4567".into());
        let default_mode = if db.setting("mode").as_deref() == Some("webtoon") { ReadMode::Webtoon } else { ReadMode::Paged };
        let default_rtl = db.setting("rtl").as_deref() == Some("1");
        let default_dual = db.setting("dual").as_deref() != Some("0");
        let dl_dir = db.setting("dl_dir").unwrap_or_else(|| default_downloads_dir().to_string_lossy().to_string());
        let manage_server = db.setting("manage_server").as_deref() != Some("0");
        let src_lang = db.setting("src_lang").unwrap_or_else(|| "en".into());
        let dl_cbz = db.setting("dl_cbz").as_deref() == Some("1");
        let auto_download = db.setting("auto_download").as_deref() == Some("1");
        let auto_dl_unread_only = db.setting("auto_dl_unread_only").as_deref() == Some("1");
        let (nav_order, nav_hidden) = parse_nav_order(db.setting("nav_order").as_deref(), db.setting("nav_hidden").as_deref());
        let sort = db.setting("library_sort").as_deref().and_then(Sort::from_key).unwrap_or(Sort::Title);
        let sort_ascending = match db.setting("library_sort_ascending").as_deref() {
            Some("1") => true,
            Some("0") => false,
            _ => sort.default_ascending(),
        };
        let theme = match db.setting("theme").as_deref() {
            Some("dark") => ThemePref::Dark,
            Some("light") => ThemePref::Light,
            _ => ThemePref::System,
        };
        let schedule_hours: i64 = db.setting("schedule_hours").and_then(|s| s.parse().ok()).unwrap_or(0);
        let last_auto_update: i64 = db.setting("last_auto_update").and_then(|s| s.parse().ok()).unwrap_or(0);
        let last_update_check: i64 = db.setting("last_update_check").and_then(|s| s.parse().ok()).unwrap_or(0);
        let check_updates_on_start = db.setting("check_updates_on_start").as_deref() == Some("1");
        let mut tracker_tokens: HashMap<String, String> = HashMap::new();
        for (svc, _) in crate::trackers::services() {
            if let Some(t) = db.tracker_token(svc) {
                tracker_tokens.insert(svc.to_string(), t);
            }
        }
        let mut app = Self {
            lib: db.library(), cats: db.categories(), lib_cat: -1, new_cat: String::new(), show_cats: false, cat_rename: None, cat_confirm_delete: None, history: db.history(), db, tx, rx, ctx: cc.egui_ctx.clone(), cover_retry_after: HashMap::new(), heal_started: false,
            tab: Tab::Library, screen: Screen::Main, toast: String::new(),
            lib_query: String::new(), sort, sort_ascending, only_unread: false, updating: 0,
            browse_tab: BrowseTab::Sources, sources: vec![], sources_loading: false, source_filter: String::new(),
            exts: vec![], exts_loading: false, ext_filter: String::new(), ext_busy: vec![],
            cur_source: None, mode: Mode::Popular, query: String::new(), page: 1, results: vec![],
            has_next: false, list_loading: false, list_req: 0, list_err: None,
            manga: None, mchapters: vec![], ch_bookmarked_only: false, manga_loading: false, back_to: Screen::Main,
            reader: None, images: HashMap::new(), inflight: 0, queue: VecDeque::new(),
            server, default_mode, default_rtl, default_dual,
            meta_pending: 0, meta_total: 0, meta_failed: 0,
            srv: ServerManager::new(cc.egui_ctx.clone()), manage_server, last_srv: SrvStatus::NotInstalled,
            stores: vec![], store_input: String::new(), src_lang,
            tracker_tokens, tracker_service: crate::trackers::ANILIST.to_string(), tracker_open: false, tracker_manga_id: 0, tracker_query: String::new(), tracker_hits: vec![], tracker_loading: false, tracker_status: HashMap::new(),
            migrate_open: false, migrate_from: 0, migrate_source: "mangadex".into(), migrate_query: String::new(), migrate_hits: vec![], migrate_loading: false,
            update_checking: false, update_info: None, meta_search: None,
            hidden_unlocked: false, hidden_pin_input: String::new(), hidden_confirm: String::new(), hidden_error: String::new(), hidden_items: vec![], hidden_pin_current: String::new(), hidden_pin_new: String::new(), hidden_pin_confirm: String::new(), hidden_pin_msg: String::new(),
            theme, schedule_hours, last_auto_update, last_update_check, check_updates_on_start,
            undo_remove: None, global_search_open: false, global_query: String::new(), global_results: vec![], global_loading: false, global_pending: 0,
            nav_order, nav_hidden,
            dl_dir, import_progress: None, dl_cbz, auto_download, auto_dl_unread_only, dl_queue: vec![], dl_running: false, dl_paused: false, dl_next_id: 0, downloaded: HashSet::new(),
        };
        // Start on the first visible tab (usually Library, unless the user hid it).
        // The Hidden section always starts locked, so never land on it at startup.
        app.tab = first_visible_tab(&app.nav_order, &app.nav_hidden);
        if app.tab == Tab::Hidden {
            app.tab = Tab::Library;
        }
        // Visible library/state loads must already exclude hidden series.
        app.refresh_lib();
        // Optional installer component ("set up Suwayomi on first launch"): consume
        // the marker exactly once. The in-app Settings download stays available too.
        if app.manage_server && !app.srv.installed() {
            if let Some(key) = app.srv.installer_setup_request() {
                let already = app.db.setting("installer_suwayomi_key").as_deref() == Some(key.as_str());
                if !already {
                    app.db.set_setting("installer_suwayomi_key", &key);
                    app.toast = "Setting up Suwayomi-Server (you chose this in the installer)…".into();
                    app.srv.install();
                }
                app.srv.clear_installer_setup_requests();
            }
        }
        if app.manage_server && app.srv.installed() {
            app.srv.start();
        }
        app.last_srv = app.srv.status();
        app.load_sources();
        // Downloads import runs once sources finish loading / the server comes up
        // (see Msg::Sources and on_server_up) — searching an extension before the
        // server is reachable would fail and strand folders as "unresolved".
        app
    }

    // ---------- plumbing ----------
    fn spawn<F: FnOnce() -> Msg + Send + 'static>(&self, f: F) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        });
    }

    /// URL of the Suwayomi server in use: the managed one, or the user's own.
    fn base(&self) -> String {
        if self.manage_server { self.srv.base_url() } else { self.server.clone() }
    }

    fn server_ready(&self) -> bool {
        !self.manage_server || self.srv.status() == SrvStatus::Running
    }

    fn source(&self, id: &str) -> Option<Arc<dyn Source>> {
        if id == "mangadex" {
            return Some(Arc::new(MangaDex));
        }
        id.strip_prefix("tachidesk:").map(|sid| Arc::new(Suwayomi::new(&self.base(), sid)) as Arc<dyn Source>)
    }

    fn builtin_sources() -> Vec<SourceInfo> {
        vec![SourceInfo { id: "mangadex".into(), name: "MangaDex".into(), lang: "en".into(), latest: true, nsfw: false }]
    }

    fn load_sources(&mut self) {
        if !self.server_ready() {
            self.sources = Self::builtin_sources();
            self.sources_loading = false;
            return;
        }
        self.sources_loading = true;
        let base = self.base();
        self.spawn(move || Msg::Sources(suwayomi::list_sources(&base)));
    }

    fn load_exts(&mut self) {
        if !self.server_ready() {
            return;
        }
        self.exts_loading = true;
        let base = self.base();
        self.spawn(move || Msg::Exts(suwayomi::list_extensions(&base)));
    }

    fn load_stores(&mut self) {
        if !self.server_ready() {
            self.stores.clear();
            return;
        }
        let base = self.base();
        self.spawn(move || Msg::Stores(suwayomi::list_stores(&base)));
    }

    /// Called once each time the managed server becomes reachable.
    fn on_server_up(&mut self) {
        self.retry_failed_images();
        self.heal_missing_covers_once();
        // Extensions are reachable now: fold in any downloaded series not yet catalogued.
        self.import_downloaded(false);
        let base = self.base();
        // The Keiyoushi repository is added once, on first run; removing it later sticks.
        let done = self.db.setting("default_store_done").as_deref() == Some("1");
        self.spawn(move || Msg::StoreReady(if done { Ok(()) } else { suwayomi::add_store(&base, server::DEFAULT_STORE) }));
    }

    fn refresh_lib(&mut self) {
        // Visible library only: hidden series never appear here (they live in the
        // locked Hidden section, while library() itself still returns everything).
        self.lib = self.db.library().into_iter().filter(|m| !self.db.manga_hidden(m.id)).collect();
        self.cats = self.db.categories();
        // a deleted shelf must not stay selected
        if self.lib_cat > 0 && !self.cats.iter().any(|c| c.id == self.lib_cat) {
            self.lib_cat = -1;
        }
        self.history = self.db.history();
    }

    fn category_label(&self, id: i64) -> String {
        if id == 0 {
            "Uncategorised".to_string()
        } else {
            self.cats.iter().find(|c| c.id == id).map(|c| c.name.clone()).unwrap_or_else(|| "Uncategorised".to_string())
        }
    }

    /// Persists the sidebar order/visibility and, if the tab being shown was just
    /// hidden, falls back to the first visible tab (so the user is never stranded
    /// on a page that no longer has a sidebar entry).
    fn save_nav_settings(&mut self) {
        self.db.set_setting("nav_order", &encode_nav_order(&self.nav_order));
        self.db.set_setting("nav_hidden", &encode_nav_hidden(&self.nav_hidden));
        if self.nav_hidden.contains(&self.tab) {
            self.tab = first_visible_tab(&self.nav_order, &self.nav_hidden);
        }
    }

    fn request_image(&mut self, url: &str, cover: bool) {
        if self.images.contains_key(url) {
            return;
        }
        self.images.insert(url.to_string(), (Img::Loading, cover));
        if self.inflight < MAX_INFLIGHT {
            self.start_image(url.to_string(), cover);
        } else {
            self.queue.push_back((url.to_string(), cover));
        }
    }

    fn start_image(&mut self, url: String, cover: bool) {
        self.inflight += 1;
        self.spawn(move || {
            let r = (|| -> Result<ColorImage> {
                let fetch = |u: &str| -> Result<Vec<u8>> { Ok(crate::source::client().get(u).send()?.error_for_status()?.bytes()?.to_vec()) };
                let bytes: Vec<u8> = if url.starts_with("file:") || url.starts_with("cbz:") {
                    downloads::read_local(&url)?
                } else if cover {
                    // cache first, so covers work offline; refreshing overwrites the cache entry
                    match covers::read(&url) {
                        Some(b) => b,
                        None => {
                            let b = fetch(&url)?;
                            covers::write(&url, &b);
                            b
                        }
                    }
                } else {
                    fetch(&url)?
                };
                let mut img = match image::load_from_memory(&bytes) {
                    Ok(i) => i,
                    Err(e) => {
                        if cover { covers::remove(&url); } // corrupt cache entry: refetch next time
                        return Err(e.into());
                    }
                };
                if cover {
                    img = img.thumbnail(300, 450);
                } else if img.width() > 1800 {
                    img = img.resize(1800, u32::MAX, image::imageops::FilterType::Triangle);
                }
                let rgba = img.to_rgba8();
                Ok(ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()))
            })();
            Msg::Img(url, r)
        });
    }

    fn tex(&mut self, url: &str, cover: bool) -> Option<TextureHandle> {
        match self.images.get(url) {
            Some((Img::Ready(t), _)) => Some(t.clone()),
            // Failed covers are retried (the metadata refresh may have re-resolved a dead
            // Suwayomi key and cached a fresh cover), but throttled so a permanently
            // broken URL doesn't hammer the server on every frame. Failed *pages* are
            // left alone — the reader re-requests visible pages on its own.
            Some((Img::Failed, true)) => {
                let now = std::time::Instant::now();
                if self.cover_retry_after.get(url).map(|t| now >= *t).unwrap_or(true) {
                    self.cover_retry_after.insert(url.to_string(), now + std::time::Duration::from_secs(30));
                    self.images.remove(url);
                    self.request_image(url, cover);
                }
                None
            }
            Some(_) => None,
            None => {
                self.request_image(url, cover);
                None
            }
        }
    }

    fn poll(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Sources(r) => {
                    self.sources_loading = false;
                    let mut v = Self::builtin_sources();
                    match r {
                        Ok(s) => v.extend(s),
                        Err(_) => {}
                    }
                    self.db.save_sources(&v);
                    self.sources = v;
                    // Source folder names are known now: retry the downloads import so
                    // Suwayomi-backed series can be matched too.
                    self.import_downloaded(false);
                }
                Msg::Exts(r) => {
                    self.exts_loading = false;
                    match r {
                        Ok(mut e) => {
                            e.sort_by(|a, b| b.installed.cmp(&a.installed).then(a.lang.cmp(&b.lang)).then(a.name.cmp(&b.name)));
                            self.exts = e;
                        }
                        Err(e) => self.toast = format!("Extension list failed (is Suwayomi-Server running?): {e}"),
                    }
                }
                Msg::ExtDone(pkg, r) => {
                    self.ext_busy.retain(|p| *p != pkg);
                    if let Err(e) = r {
                        self.toast = format!("Extension action failed: {e}");
                    }
                    self.load_exts();
                    self.load_sources();
                }
                Msg::List(req, r) => {
                    if req != self.list_req {
                        continue;
                    }
                    self.list_loading = false;
                    match r {
                        Ok((items, next)) => {
                            self.list_err = None;
                            // Hidden series must not appear when browsing either.
                            let hidden = self.db.hidden_keys();
                            let sid = self.cur_source.as_ref().map(|s| s.id.clone()).unwrap_or_default();
                            self.results.extend(items.into_iter().filter(|m| !hidden.contains(&canonical_key(&sid, &m.title))));
                            self.has_next = next;
                        }
                        Err(e) => self.list_err = Some(e.to_string()),
                    }
                }
                Msg::Details(id, r) => {
                    if let Ok(e) = r {
                        self.apply_details(id, &e);
                    }
                }
                Msg::MetaRefreshed(id, bulk, r) => {
                    if bulk {
                        self.meta_pending = self.meta_pending.saturating_sub(1);
                    }
                    match r {
                        Ok((e, cover_updated)) => {
                            let old_cover = self.db.manga(id).and_then(|m| m.cover);
                            self.apply_details(id, &e);
                            if cover_updated {
                                // the cache now holds the fresh image: drop the old texture so it reloads
                                for u in [e.cover.clone(), old_cover].into_iter().flatten() {
                                    self.images.remove(&u);
                                }
                            }
                        }
                        Err(_) if bulk => self.meta_failed += 1,
                        Err(e) => self.toast = format!("Refresh failed: {e}"),
                    }
                    if bulk && self.meta_pending == 0 {
                        self.toast = if self.meta_failed == 0 {
                            format!("Refreshed {} titles", self.meta_total)
                        } else {
                            format!("Refreshed {} of {} titles ({} failed — offline or source error)", self.meta_total - self.meta_failed, self.meta_total, self.meta_failed)
                        };
                    }
                }
                Msg::ImportProgress(done, total, label) => {
                    self.import_progress = Some((done, total, label));
                }
                Msg::ImportDone(found, added, unresolved) => {
                    self.import_progress = None;
                    self.apply_downloaded_import(found, added, unresolved);
                }
                Msg::Chapters(id, r) => {
                    if self.manga.as_ref().map(|m| m.id) == Some(id) {
                        self.manga_loading = false;
                    }
                    match r {
                        Ok(c) => {
                            let _ = self.db.save_chapters(id, &c);
                            if self.manga.as_ref().map(|m| m.id) == Some(id) {
                                self.mchapters = self.db.chapters(id);
                                self.scan_downloaded();
                            }
                        }
                        Err(e) => self.toast = format!("Chapter fetch failed: {e}"),
                    }
                    self.refresh_lib();
                }
                Msg::Updated(id, r) => {
                    self.updating = self.updating.saturating_sub(1);
                    let mut queued = 0usize;
                    if let Ok(c) = r {
                        let before = self.db.setting("last_library_update").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
                        let _ = self.db.save_chapters(id, &c);
                        queued = self.queue_auto_downloads(id, before);
                    }
                    if self.updating == 0 {
                        // the watermark advances only once a full sweep finished, so
                        // chapters seen mid-sweep still count as new next time around
                        self.db.set_setting("last_library_update", &crate::db::now().to_string());
                        self.toast = if queued > 0 {
                            format!("Library updated · auto-downloaded {queued} new chapter(s)")
                        } else {
                            "Library updated".into()
                        };
                    }
                    self.refresh_lib();
                }
                Msg::Pages(cid, r) => {
                    if let Some(rd) = self.reader.as_mut() {
                        if rd.chapters.get(rd.idx).map(|c| c.id) == Some(cid) {
                            rd.loading = false;
                            match r {
                                Ok(p) if p.is_empty() => rd.error = Some("This chapter has no pages".into()),
                                Ok(p) => {
                                    let start = rd.start_page.min(p.len() - 1);
                                    rd.page = if rd.dual && rd.mode == ReadMode::Paged { clamp_cur(p.len(), start, true) } else { start };
                                    rd.scroll_to = Some(rd.page);
                                    rd.pages = p;
                                }
                                Err(e) => rd.error = Some(e.to_string()),
                            }
                        }
                    }
                }
                Msg::StoreReady(r) => {
                    match r {
                        Ok(()) => self.db.set_setting("default_store_done", "1"),
                        Err(e) => self.toast = format!("Could not add the extension repository: {e}"),
                    }
                    self.load_stores();
                    self.load_sources();
                    self.load_exts();
                }
                Msg::TrackerSearch(svc, _, r) => {
                    self.tracker_loading = false;
                    match r {
                        Ok(hits) => self.tracker_hits = hits,
                        Err(e) => self.toast = format!("Tracker search failed: {e}"),
                    }
                    let _ = svc;
                }
                Msg::TrackerWhoami(svc, r) => match r {
                    Ok(name) => self.toast = format!("{} connected as {name}", svc),
                    Err(e) => self.toast = format!("Tracker token check failed: {e}"),
                },
                Msg::TrackerPushed(svc, r) => match r {
                    Ok(p) => {
                        self.tracker_status.entry(self.tracker_manga_id).or_default().insert(svc.clone(), p.clone());
                        self.toast = format!("{} updated: chapter {}", svc, p.chapters_read);
                    }
                    Err(e) => self.toast = format!("Tracker update failed: {e}"),
                },
                Msg::BackupDone(kind, r) => {
                    match r {
                        Ok(msg) => {
                            self.toast = msg;
                            if kind == "restore" {
                                // settings (server, downloads folder, nav, tokens…) may
                                // have changed underneath us: reload the visible state
                                self.refresh_lib();
                                if let Some(s) = self.db.setting("server") { self.server = s; }
                                if let Some(d) = self.db.setting("dl_dir") { self.dl_dir = d; }
                                if let Some(t) = self.db.tracker_token(crate::trackers::ANILIST) { self.tracker_tokens.insert(crate::trackers::ANILIST.into(), t); }
                                if let Some(t) = self.db.tracker_token(crate::trackers::MAL) { self.tracker_tokens.insert(crate::trackers::MAL.into(), t); }
                                let (o, h) = parse_nav_order(self.db.setting("nav_order").as_deref(), self.db.setting("nav_hidden").as_deref());
                                self.nav_order = o;
                                self.nav_hidden = h;
                                self.load_sources();
                                self.scan_downloaded();
                            }
                        }
                        Err(e) => self.toast = format!("Backup {kind} failed: {e}"),
                    }
                }
                Msg::MigrateSearch(_, _, r) => {
                    self.migrate_loading = false;
                    match r {
                        Ok(hits) => self.migrate_hits = hits,
                        Err(e) => self.toast = format!("Migration search failed: {e}"),
                    }
                }
                Msg::MigrateChapters(new_id, snapshot, r) => {
                    match r {
                        Ok(c) => {
                            let _ = self.db.save_chapters(new_id, &c);
                            let news = self.db.chapters(new_id);
                            self.db.apply_migration_progress(new_id, &snapshot, &news);
                            self.toast = format!("Migrated — read progress carried over to the new source ({} chapters read)", self.db.read_chapter_count(new_id));
                        }
                        Err(e) => self.toast = format!("Migrated, but chapters could not be fetched ({e}); opening the series will load them"),
                    }
                    self.migrate_open = false;
                    self.refresh_lib();
                    if self.manga.as_ref().map(|m| m.id) == Some(self.migrate_from) || self.migrate_from != new_id {
                        self.open_manga(new_id, Screen::Main);
                    }
                }
                Msg::UpdateChecked(r) => {
                    self.update_checking = false;
                    match r {
                        Ok(Some(rel)) => {
                            self.update_info = Some(rel.clone());
                            self.toast = format!("TachiPi {} is available (you have {}) — see Settings → About", rel.version, crate::updates::current_version());
                        }
                        Ok(None) => self.toast = format!("You're up to date (TachiPi {})", crate::updates::current_version()),
                        Err(e) => self.toast = format!("Update check failed: {e}"),
                    }
                }
                Msg::GlobalSearchHit(src_name, items) => {
                    self.global_pending = self.global_pending.saturating_sub(1);
                    if self.global_pending == 0 { self.global_loading = false; }
                    let hidden = self.db.hidden_keys();
                    for e in items {
                        if hidden.contains(&canonical_key(&src_name, &e.title)) { continue; }
                        self.global_results.push((src_name.clone(), e));
                    }
                }
                Msg::Stores(r) => {
                    if let Ok(v) = r { self.stores = v; }
                }
                Msg::StoreDone(r) => {
                    if let Err(e) = r {
                        self.toast = format!("Repository change failed: {e}");
                    }
                    self.load_stores();
                    self.load_exts();
                    self.load_sources();
                }
                Msg::DlDone(id, r) => {
                    self.dl_running = false;
                    if let Some(pos) = self.dl_queue.iter().position(|j| j.id == id) {
                        let cancelled = self.dl_queue[pos].prog.cancel.load(AO::SeqCst);
                        match r {
                            Ok(()) => { self.dl_queue.remove(pos); }
                            Err(_) if cancelled && self.dl_paused => {
                                let j = &mut self.dl_queue[pos];
                                j.prog = Arc::new(Progress::default());
                                j.state = DlState::Queued;
                            }
                            Err(_) if cancelled => { self.dl_queue.remove(pos); }
                            Err(e) => self.dl_queue[pos].state = DlState::Failed(e.to_string()),
                        }
                    }
                    self.scan_downloaded();
                    self.pump_downloads();
                }
                Msg::Img(url, r) => {
                    self.inflight = self.inflight.saturating_sub(1);
                    let cover = self.images.get(&url).map(|x| x.1).unwrap_or(false);
                    match r {
                        Ok(ci) => {
                            let t = self.ctx.load_texture(&url, ci, egui::TextureOptions::LINEAR);
                            self.images.insert(url, (Img::Ready(t), cover));
                        }
                        Err(_) => {
                            self.images.insert(url, (Img::Failed, cover));
                        }
                    }
                    while self.inflight < MAX_INFLIGHT {
                        match self.queue.pop_front() {
                            Some((u, c)) => {
                                if self.images.contains_key(&u) {
                                    self.start_image(u, c);
                                }
                            }
                            None => break,
                        }
                    }
                }
            }
        }
    }

    // ---------- downloads ----------
    fn source_dir_name(&self, id: &str) -> Option<String> {
        if id == "mangadex" {
            return Some("MangaDex (EN)".into());
        }
        let (n, l) = self.sources.iter().find(|s| s.id == id).map(|s| (s.name.clone(), s.lang.clone())).or_else(|| self.db.source_info(id))?;
        Some(format!("{} ({})", n, l.to_uppercase()))
    }

    /// Maps an on-disk source folder ("Weeb Central (EN)") back to its extension/source id,
    /// using the live source list first, then the saved sources table.
    fn source_id_for_dir(&self, source_dir: &str) -> Option<String> {
        let want = source_dir.to_lowercase();
        if want == "mangadex (en)" {
            return Some("mangadex".to_string());
        }
        if let Some(s) = self.sources.iter().find(|s| self.source_dir_name(&s.id).map(|d| d.to_lowercase()) == Some(want.clone())) {
            return Some(s.id.clone());
        }
        self.db.all_sources().into_iter().find_map(|(id, name, lang)| {
            if format!("{} ({})", name, lang.to_uppercase()).to_lowercase() == want {
                Some(id)
            } else {
                None
            }
        })
    }

    fn manga_dl_dir(&self, m: &Manga) -> Option<PathBuf> {
        Some(downloads::manga_dir(&PathBuf::from(&self.dl_dir), &self.source_dir_name(&m.source)?, &m.title))
    }

    fn chapter_path(&self, m: &Manga, ch: &Chapter) -> Option<PathBuf> {
        downloads::find_chapter(&self.manga_dl_dir(m)?, &ch.scanlator, &ch.name)
    }

    fn scan_downloaded(&mut self) {
        self.downloaded.clear();
        if let Some(m) = &self.manga {
            if let Some(dir) = self.manga_dl_dir(m) {
                let list: Vec<_> = self.mchapters.iter().map(|c| (c.id, c.scanlator.clone(), c.name.clone())).collect();
                self.downloaded = downloads::downloaded_set(&dir, &list);
            }
        }
    }

    /// Scans the downloads folder and brings every series found there into the library:
    /// known series are favourited; unknown ones are looked up on the *same* extension
    /// (resolved from the source folder) by exact title and added if found.
    /// Background worker with per-folder progress; results apply on the UI thread.
    fn import_downloaded(&mut self, _announce: bool) {
        if self.import_progress.is_some() {
            return; // already running
        }
        let root = PathBuf::from(&self.dl_dir);
        let known: Vec<(String, String, bool, String)> = self
            .db
            .all_manga()
            .into_iter()
            // Hidden series are invisible to the import too: it must not re-favourite
            // (un-hide) them just because their downloaded folder exists.
            .filter(|m| !m.hidden)
            .map(|m| (m.source.clone(), downloads::valid_filename(&m.title).to_lowercase(), m.favorite, m.title.clone()))
            .collect();
        let saved_map: Vec<(String, String)> = self
            .db
            .all_sources()
            .into_iter()
            .map(|(id, name, lang)| (format!("{} ({})", name, lang.to_uppercase()).to_lowercase(), id))
            .collect();
        let live_map: Vec<(String, String)> =
            self.sources.iter().filter_map(|s| self.source_dir_name(&s.id).map(|d| (d.to_lowercase(), s.id.clone()))).collect();
        let mut src_cache: HashMap<String, Option<Arc<dyn Source>>> = HashMap::new();
        for dir in live_map.iter().chain(saved_map.iter()) {
            src_cache.entry(dir.0.clone()).or_insert_with(|| self.source(&dir.1));
        }
        src_cache.entry("mangadex (en)".into()).or_insert_with(|| self.source("mangadex"));
        self.import_progress = Some((0, 0, "Scanning downloads…".into()));
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let found = downloads::scan_downloaded_series(&root);
            let total = found.len();
            let mut added: Vec<String> = vec![];
            let mut unresolved: Vec<String> = vec![];
            for (i, s) in found.iter().enumerate() {
                let _ = tx.send(Msg::ImportProgress(i, total, format!("{} — {}", s.source_dir, s.title_dir)));
                ctx.request_repaint();
                let src_key = s.source_dir.to_lowercase();
                let want_id = live_map.iter().chain(saved_map.iter()).find(|(d, _)| *d == src_key).map(|(_, id)| id.clone());
                let matches: Vec<&(String, String, bool, String)> = known
                    .iter()
                    .filter(|(src, ttl, _, _)| ttl == &s.title_dir.to_lowercase() && want_id.as_deref() == Some(src.as_str()))
                    .collect();
                if let Some((_, _, favorite, title)) = matches.iter().find(|m| m.2).or_else(|| matches.first()) {
                    if !favorite {
                        added.push(title.clone());
                    }
                    continue;
                }
                let Some(src) = src_cache.get(&src_key).cloned().flatten() else {
                    unresolved.push(s.title_dir.clone());
                    continue;
                };
                match src.resolve_by_title(&s.title_dir) {
                    Ok(Some(entry)) => {
                        let stored = want_id.as_ref().and_then(|sid| {
                            let db = Db::open_existing().ok()?;
                            let id = db.upsert_manga(sid, &entry).ok()?;
                            db.set_favorite(id, true);
                            db.update_details(id, &entry);
                            Some(entry.title.clone())
                        });
                        match stored {
                            Some(t) => added.push(t),
                            None => unresolved.push(s.title_dir.clone()),
                        }
                    }
                    _ => unresolved.push(s.title_dir.clone()),
                }
            }
            let _ = tx.send(Msg::ImportProgress(total, total, String::new()));
            let _ = tx.send(Msg::ImportDone(total, added, unresolved));
            ctx.request_repaint();
        });
    }

    /// Reports an import outcome. `added` titles that were already-known rows are
    /// favourited here (search-and-add already persisted on the worker thread).
    fn apply_downloaded_import(&mut self, found: usize, added: Vec<String>, unresolved: Vec<String>) {
        if found == 0 {
            self.toast = format!("No downloaded chapters found in {} (check Settings → Downloads → Folder).", self.dl_dir);
            return;
        }
        let known = self.db.all_manga();
        for title in &added {
            if let Some(m) = known.iter().find(|m| !m.favorite && &m.title == title) {
                self.db.set_favorite(m.id, true);
            }
        }
        self.scan_downloaded();
        self.refresh_lib();
        let mut parts: Vec<String> = vec![];
        if !added.is_empty() {
            parts.push(format!("Added {} series to your library: {}", added.len(), added.join(", ")));
        }
        if !unresolved.is_empty() {
            parts.push(format!("{} folder(s) had no exact match on their extension: {}", unresolved.len(), unresolved.join(", ")));
        }
        self.toast = if parts.is_empty() {
            format!("Checked {found} downloaded series — all already in your library.")
        } else {
            parts.join(" · ")
        };
    }

    /// Progress bar shown while a downloads import runs (Library toolbar + Settings).
    fn ui_import_progress(&mut self, ui: &mut egui::Ui) {
        if let Some((done, total, label)) = &self.import_progress {
            let frac = if *total == 0 { 0.0 } else { *done as f32 / *total as f32 };
            ui.add(egui::ProgressBar::new(frac).text(format!("Importing downloads… {done}/{total} {label}")).desired_width(420.0));
        }
    }

    /// Queues chapters first seen after `since` for one series, when the global
    /// switch and the series' own toggle are both on. Returns how many were queued.
    /// Already-downloaded or already-queued chapters are skipped, as are read ones
    /// when the "unread only" option is on.
    fn queue_auto_downloads(&mut self, manga_id: i64, since: i64) -> usize {
        if !self.auto_download || !self.db.manga_auto_download(manga_id) {
            return 0;
        }
        let Some(m) = self.db.manga(manga_id) else { return 0 };
        let news = self.db.new_chapters_since(manga_id, since);
        if news.is_empty() {
            return 0;
        }
        // reuse the manual queue path, but for this series rather than the open one
        let Some(src) = self.source(&m.source) else { return 0 };
        let Some(mdir) = self.manga_dl_dir(&m) else { return 0 };
        let on_disk = downloads::downloaded_set(&mdir, &news.iter().map(|c| (c.id, c.scanlator.clone(), c.name.clone())).collect::<Vec<_>>());
        let mut added = 0;
        for c in news {
            if on_disk.contains(&c.id) || self.dl_queue.iter().any(|j| j.chapter_id == c.id) {
                continue;
            }
            if self.auto_dl_unread_only && c.read {
                continue;
            }
            self.dl_next_id += 1;
            self.dl_queue.push(DlJob {
                id: self.dl_next_id,
                chapter_id: c.id,
                manga_title: m.title.clone(),
                chapter_name: c.name.clone(),
                src: src.clone(),
                mkey: m.key.clone(),
                ckey: c.key.clone(),
                mdir: mdir.clone(),
                dirname: downloads::chapter_dir_name(&c.scanlator, &c.name, false),
                cbz: self.dl_cbz,
                prog: Arc::new(Progress::default()),
                state: DlState::Queued,
            });
            added += 1;
        }
        if added > 0 {
            self.pump_downloads();
        }
        added
    }

    /// Reports read progress to every tracker linked for a series. Never lowers the
    /// remote count: the tracker is read first and only a strictly higher local
    /// count is pushed (errors are reported, not fatal).
    fn push_tracker_progress(&mut self, manga_id: i64) {
        let local = self.db.read_chapter_count(manga_id);
        for (svc, _) in crate::trackers::services() {
            let Some(token) = self.tracker_tokens.get(svc).cloned() else { continue };
            let Some((remote_id, _)) = self.db.tracker_link(manga_id, svc) else { continue };
            let svc = svc.to_string();
            let (remote_id2, token2, local2) = (remote_id.clone(), token.clone(), local);
            // read first so we never go backwards
            self.spawn(move || {
                let r = crate::trackers::read_progress(&svc, &token2, &remote_id2).and_then(|cur| {
                    if local2 > cur.chapters_read {
                        crate::trackers::push_progress(&svc, &token2, &remote_id2, local2, "")?;
                        crate::trackers::read_progress(&svc, &token2, &remote_id2)
                    } else {
                        Ok(cur)
                    }
                });
                Msg::TrackerPushed(svc.clone(), r)
            });
        }
    }

    fn queue_download(&mut self, chs: Vec<Chapter>) {
        let Some(m) = self.manga.clone() else { return };
        let Some(src) = self.source(&m.source) else { return };
        let Some(mdir) = self.manga_dl_dir(&m) else {
            self.toast = "Unknown source folder name — open Browse once so source names load.".into();
            return;
        };
        let mut added = 0;
        for c in chs {
            if self.downloaded.contains(&c.id) || self.dl_queue.iter().any(|j| j.chapter_id == c.id) {
                continue;
            }
            self.dl_next_id += 1;
            self.dl_queue.push(DlJob {
                id: self.dl_next_id, chapter_id: c.id, manga_title: m.title.clone(), chapter_name: c.name.clone(),
                src: src.clone(), mkey: m.key.clone(), ckey: c.key.clone(), mdir: mdir.clone(),
                dirname: downloads::chapter_dir_name(&c.scanlator, &c.name, false), cbz: self.dl_cbz,
                prog: Arc::new(Progress::default()), state: DlState::Queued,
            });
            added += 1;
        }
        if added > 0 {
            self.toast = format!("Queued {added} chapter(s)");
        }
        self.pump_downloads();
    }

    fn pump_downloads(&mut self) {
        if self.dl_running || self.dl_paused {
            return;
        }
        let Some(j) = self.dl_queue.iter_mut().find(|j| matches!(j.state, DlState::Queued)) else { return };
        j.state = DlState::Running;
        let (id, src, mk, ck, dir, name, cbz, prog) = (j.id, j.src.clone(), j.mkey.clone(), j.ckey.clone(), j.mdir.clone(), j.dirname.clone(), j.cbz, j.prog.clone());
        self.dl_running = true;
        self.spawn(move || Msg::DlDone(id, downloads::download_chapter(&*src, &mk, &ck, &dir, &name, cbz, &prog)));
    }

    fn set_paused(&mut self, paused: bool) {
        self.dl_paused = paused;
        if paused {
            for j in self.dl_queue.iter().filter(|j| matches!(j.state, DlState::Running)) {
                j.prog.cancel.store(true, AO::SeqCst);
            }
        } else {
            self.pump_downloads();
        }
    }

    fn cancel_download(&mut self, id: u64) {
        if let Some(pos) = self.dl_queue.iter().position(|j| j.id == id) {
            if matches!(self.dl_queue[pos].state, DlState::Running) {
                self.dl_queue[pos].prog.cancel.store(true, AO::SeqCst); // removed when the worker returns
            } else {
                self.dl_queue.remove(pos);
            }
        }
    }

    fn delete_download(&mut self, ch: &Chapter) {
        if let Some(m) = self.manga.clone() {
            if let Some(dir) = self.manga_dl_dir(&m) {
                if let Err(e) = downloads::delete_chapter(&dir, &ch.scanlator, &ch.name) {
                    self.toast = format!("Delete failed: {e}");
                }
            }
        }
        self.scan_downloaded();
    }

    // ---------- actions ----------
    /// Library search with `term` pre-filled (from a clicked author/genre tag).
    fn search_library_term(&mut self, term: &str) {
        self.lib_query = term.to_string();
        self.only_unread = false;
        self.screen = Screen::Main;
        self.tab = Tab::Library;
        self.refresh_lib();
    }

    /// Global search: opens the source this manga came from in Search mode with
    /// `term` as the query. Falls back to a toast when that source is gone.
    fn search_source_term(&mut self, source_id: &str, term: &str) {
        let info = self.sources.iter().find(|s| s.id == source_id).cloned()
            .or_else(|| self.db.source_info(source_id).map(|(name, lang)| SourceInfo { id: source_id.to_string(), name, lang, latest: true, nsfw: false }))
            .or_else(|| if source_id == "mangadex" { Some(SourceInfo { id: "mangadex".into(), name: "MangaDex".into(), lang: "en".into(), latest: true, nsfw: false }) } else { None });
        match info {
            Some(info) => {
                self.screen = Screen::Main;
                self.tab = Tab::Browse;
                self.browse_tab = BrowseTab::Sources;
                self.cur_source = Some(info);
                self.mode = Mode::Search;
                self.query = term.to_string();
                self.fetch_list(true);
            }
            None => {
                self.toast = format!("Can't search — the source for this series (\"{source_id}\") is no longer installed. Library search still works.");
            }
        }
    }

    fn open_source(&mut self, s: SourceInfo) {
        self.cur_source = Some(s);
        self.mode = Mode::Popular;
        self.query.clear();
        self.fetch_list(true);
    }

    fn fetch_list(&mut self, reset: bool) {
        let Some(info) = self.cur_source.clone() else { return };
        let Some(src) = self.source(&info.id) else { return };
        if reset {
            self.results.clear();
            self.page = 1;
            self.has_next = false;
        } else {
            self.page += 1;
        }
        self.list_req += 1;
        let (req, page, mode, q) = (self.list_req, self.page, self.mode, self.query.clone());
        self.list_loading = true;
        self.list_err = None;
        self.spawn(move || {
            Msg::List(req, match mode {
                Mode::Popular => src.popular(page),
                Mode::Latest => src.latest(page),
                Mode::Search => src.search(&q, page),
            })
        });
    }

    fn open_manga(&mut self, id: i64, from: Screen) {
        // Defence in depth: a hidden series can only be opened from the (unlocked)
        // Hidden section. Every other entry point is filtered out already.
        if self.db.manga_hidden(id) && !self.hidden_unlocked {
            self.toast = "That series is hidden. Unlock the Hidden section to open it.".into();
            return;
        }
        self.manga = self.db.manga(id);
        self.mchapters = self.db.chapters(id);
        self.scan_downloaded();
        self.back_to = from;
        self.screen = Screen::Manga;
        self.fetch_manga(id, false);
    }

    fn fetch_manga(&mut self, id: i64, with_cover: bool) {
        let Some(m) = self.manga.clone() else { return };
        let Some(src) = self.source(&m.source) else { return };
        self.manga_loading = true;
        let key = m.key.clone();
        let s2 = src.clone();
        let k2 = key.clone();
        if with_cover {
            let cur = m.cover.clone();
            let title = m.title.clone();
            self.spawn(move || Msg::MetaRefreshed(id, false, refresh_meta_title(&*s2, &k2, &title, cur)));
        } else {
            self.spawn(move || Msg::Details(id, s2.details(&k2)));
        }
        self.spawn(move || Msg::Chapters(id, src.chapters(&key)));
    }

    fn open_entry(&mut self, e: &MangaEntry) {
        let Some(info) = self.cur_source.clone() else { return };
        if let Ok(id) = self.db.upsert_manga(&info.id, e) {
            self.open_manga(id, Screen::Main);
        }
    }

    /// Saves refreshed metadata. If the title changed, the download folder is renamed to match
    /// (like Tachiyomi does) so existing downloads stay attached to the series.
    fn apply_details(&mut self, id: i64, e: &MangaEntry) {
        let old = self.db.manga(id);
        self.db.update_details(id, e);
        if let Some(o) = old {
            if !e.title.is_empty() && o.title != e.title {
                let mut renamed = o.clone();
                renamed.title = e.title.clone();
                if let (Some(from), Some(to)) = (self.manga_dl_dir(&o), self.manga_dl_dir(&renamed)) {
                    if from.exists() && !to.exists() {
                        let _ = std::fs::rename(from, to);
                    }
                }
            }
        }
        if self.manga.as_ref().map(|m| m.id) == Some(id) {
            self.manga = self.db.manga(id);
            self.scan_downloaded();
        }
        self.refresh_lib();
    }

    /// Covers that failed (e.g. while offline) are retried instead of staying broken for the session.
    fn retry_failed_images(&mut self) {
        self.images.retain(|_, v| !matches!(v.0, Img::Failed));
    }

    /// One-shot repair for series whose stored key/cover went dead server-side (Suwayomi
    /// deletes uncached manga rows, stranding the old key). Runs when the extension server
    /// becomes reachable: any library series whose cover is missing or uncached gets its
    /// metadata refreshed, which re-resolves the key by title and re-downloads the cover.
    /// Cheap and self-limiting — healthy covers are already cached and are skipped.
    fn heal_missing_covers_once(&mut self) {
        if self.heal_started || self.meta_pending > 0 {
            return;
        }
        let mut jobs = vec![];
        for m in self.db.library() {
            let Some(full) = self.db.manga(m.id) else { continue };
            let usable = full.cover.as_ref().map(|c| covers::read(c).is_some()).unwrap_or(false);
            if usable {
                continue;
            }
            let Some(src) = self.source(&full.source) else { continue };
            jobs.push((full.id, src, full.key, full.title, full.cover));
        }
        if jobs.is_empty() {
            return;
        }
        self.heal_started = true;
        self.meta_pending = jobs.len();
        self.meta_total = jobs.len();
        self.meta_failed = 0;
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            for (id, src, key, title, cover) in jobs {
                let r = refresh_meta_title(&*src, &key, &title, cover);
                let _ = tx.send(Msg::MetaRefreshed(id, true, r));
                ctx.request_repaint();
            }
        });
    }

    /// Re-fetches details and re-downloads the cover of every library series, one at a time.
    fn refresh_library_meta(&mut self) {
        if self.meta_pending > 0 {
            return;
        }
        let mut jobs = vec![];
        for m in self.db.library() {
            if let Some(full) = self.db.manga(m.id) {
                if let Some(src) = self.source(&full.source) {
                    jobs.push((m.id, src, full.key, full.title, full.cover));
                }
            }
        }
        if jobs.is_empty() {
            return;
        }
        self.meta_pending = jobs.len();
        self.meta_total = jobs.len();
        self.meta_failed = 0;
        self.retry_failed_images();
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            for (id, src, key, title, cover) in jobs {
                let r = refresh_meta_title(&*src, &key, &title, cover);
                let _ = tx.send(Msg::MetaRefreshed(id, true, r));
                ctx.request_repaint();
            }
        });
    }

    fn update_library(&mut self) {
        if self.updating > 0 {
            return;
        }
        for m in self.db.library() {
            let Some(full) = self.db.manga(m.id) else { continue };
            let Some(src) = self.source(&full.source) else { continue };
            self.updating += 1;
            let (id, key) = (m.id, full.key);
            self.spawn(move || Msg::Updated(id, src.chapters(&key)));
        }
        if self.updating > 0 {
            self.toast = format!("Updating {} titles…", self.updating);
        }
    }

    fn open_reader(&mut self, chapter_idx: usize) {
        let Some(m) = self.manga.clone() else { return };
        let Some(ch) = self.mchapters.get(chapter_idx).cloned() else { return };
        let (mode, rtl, dual, custom) = match self.db.manga_reader(m.id) {
            Some((md, r, d)) => (if md == "webtoon" { ReadMode::Webtoon } else { ReadMode::Paged }, r, d, true),
            None => (self.default_mode, self.default_rtl, self.default_dual, false),
        };
        self.reader = Some(Reader {
            chapters: self.mchapters.clone(), idx: chapter_idx, pages: vec![], loading: true, error: None,
            page: 0, start_page: if ch.read { 0 } else { ch.last_page as usize },
            mode, rtl, dual, custom, last_visible: 0, scroll_to: None,
        });
        self.screen = Screen::Reader;
        self.load_chapter_pages(&m, &ch);
    }

    fn load_chapter_pages(&mut self, m: &Manga, ch: &Chapter) {
        let Some(src) = self.source(&m.source) else { return };
        let (mk, ck, cid) = (m.key.clone(), ch.key.clone(), ch.id);
        let local = self.chapter_path(m, ch);
        self.spawn(move || {
            let offline = local.and_then(|p| downloads::local_pages(&p).ok()).filter(|v| !v.is_empty());
            Msg::Pages(cid, match offline { Some(v) => Ok(v), None => src.pages(&mk, &ck) })
        });
    }

    fn goto_chapter(&mut self, new_idx: usize, last_page: bool) {
        let Some(m) = self.manga.clone() else { return };
        let Some(rd) = self.reader.as_mut() else { return };
        let Some(ch) = rd.chapters.get(new_idx).cloned() else { return };
        rd.idx = new_idx;
        rd.last_visible = 0;
        rd.pages.clear();
        rd.loading = true;
        rd.error = None;
        rd.page = 0;
        rd.start_page = if last_page { usize::MAX } else { 0 };
        self.images.retain(|_, v| v.1);
        self.load_chapter_pages(&m, &ch);
    }

    fn close_reader(&mut self) {
        self.reader = None;
        self.images.retain(|_, v| v.1);
        self.queue.clear();
        if let Some(m) = &self.manga {
            self.mchapters = self.db.chapters(m.id);
        }
        self.refresh_lib();
        self.screen = Screen::Manga;
    }

    fn save_progress(&mut self) {
        let mut mid = None;
        if let Some(rd) = &self.reader {
            if let Some(ch) = rd.chapters.get(rd.idx) {
                let done = !rd.pages.is_empty() && rd.last_visible + 1 >= rd.pages.len();
                self.db.set_progress(ch.id, rd.page as i64, done);
                if done {
                    mid = self.manga.as_ref().map(|m| m.id);
                }
            }
        }
        if let Some(id) = mid {
            self.push_tracker_progress(id);
        }
    }

    // ---------- widgets ----------
    /// Cover grid; returns clicked index. Items are (cover, title, unread count,
    /// in-library, optional subtitle) — the fourth field flags the top-right
    /// "✓ In library" badge, and the optional fifth is rendered directly under
    /// the title (used by Recents for chapter/date).
    fn grid(&mut self, ui: &mut egui::Ui, items: &[(Option<String>, String, i64, bool, Option<String>)]) -> Option<usize> {
        self.grid_inner(ui, items, false).0
    }

    /// Grid with drag-reorder (Library "Drag & drop" sort). Returns
    /// (clicked index, Some((from, to)) on drop). Dragging a card highlights the
    /// hovered drop target; a real drag never also counts as a click.
    fn grid_reorder(&mut self, ui: &mut egui::Ui, items: &[(Option<String>, String, i64, bool, Option<String>)]) -> (Option<usize>, Option<(usize, usize)>) {
        self.grid_inner(ui, items, true)
    }

    fn grid_inner(&mut self, ui: &mut egui::Ui, items: &[(Option<String>, String, i64, bool, Option<String>)], reorder: bool) -> (Option<usize>, Option<(usize, usize)>) {
        let mut clicked = None;
        let mut dropped: Option<(usize, usize)> = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(12.0, 14.0);
            for (i, (cover, title, badge, in_library, subtitle)) in items.iter().enumerate() {
                let text_h = if subtitle.is_some() { 52.0 } else { 34.0 };
                let sense = if reorder { Sense::click_and_drag() } else { Sense::click() };
                let (rect, resp) = ui.allocate_exact_size(vec2(CARD_W, CARD_H + text_h), sense);
                // Drag & drop reorder (Library manual sort only).
                if reorder {
                    if resp.drag_started() {
                        resp.dnd_set_drag_payload(i as u32);
                    }
                    // Highlight the card currently hovered while dragging.
                    if let Some(payload) = resp.dnd_hover_payload::<u32>() {
                        let p = ui.painter();
                        p.rect_stroke(rect.shrink(1.5), 6.0, egui::Stroke::new(3.0, Color32::from_rgb(90, 160, 255)));
                        let _ = payload;
                    }
                    // A drop lands here on button release over this card.
                    if let Some(payload) = resp.dnd_release_payload::<u32>() {
                        let from = *payload as usize;
                        if from != i && from < items.len() {
                            dropped = Some((from, i));
                        }
                    }
                }
                let cover_rect = Rect::from_min_size(rect.min, vec2(CARD_W, CARD_H));
                let p = ui.painter();
                p.rect_filled(cover_rect, 6.0, Color32::from_gray(40));
                if ui.is_rect_visible(rect) {
                    if let Some(url) = cover {
                        if let Some(t) = self.tex(url, true) {
                            let sz = t.size_vec2();
                            let scale = (CARD_W / sz.x).max(CARD_H / sz.y);
                            let (iw, ih) = (CARD_W / scale / sz.x, CARD_H / scale / sz.y);
                            let uv = Rect::from_min_max(pos2((1.0 - iw) / 2.0, (1.0 - ih) / 2.0), pos2((1.0 + iw) / 2.0, (1.0 + ih) / 2.0));
                            ui.painter().image(t.id(), cover_rect, uv, Color32::WHITE);
                        }
                    }
                    let mut job = egui::text::LayoutJob::simple(title.clone(), egui::FontId::proportional(12.5), ui.visuals().text_color(), CARD_W);
                    job.wrap.max_rows = 2;
                    let g = ui.fonts(|f| f.layout_job(job));
                    ui.painter().galley(rect.min + vec2(2.0, CARD_H + 4.0), g, Color32::WHITE);
                    if let Some(sub) = subtitle {
                        let sjob = egui::text::LayoutJob::simple(sub.clone(), egui::FontId::proportional(11.0), ui.visuals().weak_text_color(), CARD_W);
                        let sg = ui.fonts(|f| f.layout_job(sjob));
                        ui.painter().galley(rect.min + vec2(2.0, CARD_H + 34.0), sg, Color32::WHITE);
                    }
                    if *badge > 0 {
                        let br = Rect::from_min_size(rect.min + vec2(6.0, 6.0), vec2(8.0 + 8.0 * (badge.to_string().len() as f32), 18.0));
                        ui.painter().rect_filled(br, 4.0, Color32::from_rgb(40, 120, 220));
                        ui.painter().text(br.center(), egui::Align2::CENTER_CENTER, badge.to_string(), egui::FontId::proportional(12.0), Color32::WHITE);
                    }
                    if *in_library {
                        // top-right badge (opposite corner from the unread count)
                        let label = "✓ In library";
                        let w = 10.0 + label.len() as f32 * 7.0;
                        let br = Rect::from_min_size(rect.min + vec2(CARD_W - w - 6.0, 6.0), vec2(w, 18.0));
                        ui.painter().rect_filled(br, 4.0, Color32::from_rgb(46, 160, 90));
                        ui.painter().text(br.center(), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(12.0), Color32::WHITE);
                    }
                }
                if resp.hovered() {
                    ui.painter().rect_stroke(cover_rect, 6.0, egui::Stroke::new(2.0_f32, Color32::from_rgb(90, 160, 255)));
                }
                if resp.clicked() && !resp.dragged() {
                    clicked = Some(i);
                }
            }
        });
        (clicked, dropped)
    }

    fn ui_library(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Library");
            ui.add(egui::TextEdit::singleline(&mut self.lib_query).hint_text("Search library…").desired_width(220.0));
            let sort_before = self.sort;
            let asc_before = self.sort_ascending;
            egui::ComboBox::from_id_source("sort")
                .selected_text(self.sort.label())
                .show_ui(ui, |ui| {
                    for s in [Sort::Title, Sort::LastRead, Sort::LatestChapter, Sort::Unread, Sort::TotalChapters, Sort::Added, Sort::DateFetched, Sort::DragAndDrop] {
                        if ui.selectable_value(&mut self.sort, s, s.label()).changed() {
                            self.sort_ascending = s.default_ascending();
                        }
                    }
                });
            if self.sort.allows_direction() {
                let dir_label = if self.sort_ascending { "↑ Asc" } else { "↓ Desc" };
                if ui
                    .button(dir_label)
                    .on_hover_text("Toggle ascending/descending (TachiyomiJ2K sorting)")
                    .clicked()
                {
                    self.sort_ascending = !self.sort_ascending;
                }
            } else {
                ui.weak("drag cards to reorder");
            }
            if sort_before != self.sort || asc_before != self.sort_ascending {
                self.db.set_setting("library_sort", self.sort.key());
                self.db.set_setting("library_sort_ascending", if self.sort_ascending { "1" } else { "0" });
            }
            ui.checkbox(&mut self.only_unread, "Unread only");
            if ui.add_enabled(self.updating == 0, egui::Button::new("⟳ Update library")).on_hover_text("Check for new chapters").clicked() {
                self.update_library();
            }
            let label = if self.meta_pending > 0 {
                format!("Refreshing {}/{}…", self.meta_total - self.meta_pending, self.meta_total)
            } else {
                "Refresh metadata & covers".to_string()
            };
            if ui.add_enabled(self.meta_pending == 0, egui::Button::new(label)).on_hover_text("Re-fetch details and re-download the cover of every series").clicked() {
                self.refresh_library_meta();
            }
            if ui.add_enabled(self.import_progress.is_none(), egui::Button::new("Import downloaded"))
                .on_hover_text("Add series found in the downloads folder to your library (searching the same extension for unknown ones)")
                .clicked() {
                self.import_downloaded(true);
            }
            self.ui_import_progress(ui);
        });
        ui.horizontal(|ui| {
            ui.label("Shelf:");
            let sel = if self.lib_cat == -1 {
                "All shelves".to_string()
            } else {
                format!("{} ({})", self.category_label(self.lib_cat), self.lib_count(self.lib_cat))
            };
            egui::ComboBox::from_id_source("libcat").selected_text(sel).show_ui(ui, |ui| {
                if ui.selectable_label(self.lib_cat == -1, format!("All shelves ({})", self.lib.len())).clicked() { self.lib_cat = -1; }
                if ui.selectable_label(self.lib_cat == 0, format!("Uncategorised ({})", self.lib_count(0))).clicked() { self.lib_cat = 0; }
                for c in self.cats.clone() {
                    if ui.selectable_label(self.lib_cat == c.id, format!("{} ({})", c.name, self.lib_count(c.id))).clicked() {
                        self.lib_cat = c.id;
                    }
                }
            });
            if ui.button("🏷 Manage…").on_hover_text("Create, rename, reorder or delete categories").clicked() {
                self.show_cats = true;
            }
        });
        ui.separator();
        let q = self.lib_query.to_lowercase();
        let mut items: Vec<LibManga> = self
            .lib
            .iter()
            .filter(|m| !self.db.manga_hidden(m.id) && (self.lib_cat == -1 || self.db.manga_category(m.id) == self.lib_cat) && lib_matches(m, &q) && (!self.only_unread || m.unread > 0))
            .cloned()
            .collect();
        sort_library(&mut items, self.sort, self.sort_ascending);
        if self.lib.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| ui.label("Your library is empty. Use Browse to find a series and add it."));
            return;
        }
        if items.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| ui.label("No series on this shelf (yet)."));
            return;
        }
        let cells: Vec<_> = items.iter().map(|m| (m.cover.clone(), m.title.clone(), m.unread, false, None)).collect();
        let manual = self.sort == Sort::DragAndDrop;
        let mut hit = None;
        let mut drop_pair: Option<(usize, usize)> = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            if manual {
                let (c, d) = self.grid_reorder(ui, &cells);
                hit = c;
                drop_pair = d;
            } else {
                hit = self.grid(ui, &cells);
            }
        });
        if let Some((from, to)) = drop_pair {
            // Move within the currently visible (filtered) list, then persist the
            // whole visible order. Series hidden by the current filter keep their
            // previous positions relative to each other.
            if from < items.len() && to < items.len() {
                let it = items.remove(from);
                items.insert(to, it);
                let ids: Vec<i64> = items.iter().map(|m| m.id).collect();
                self.db.set_library_order(&ids);
                self.refresh_lib();
                self.toast = "Library order updated".into();
                return;
            }
        }
        if let Some(i) = hit {
            self.open_manga(items[i].id, Screen::Main);
        }
    }

    fn lib_count(&self, cat: i64) -> usize {
        self.lib.iter().filter(|m| self.db.manga_category(m.id) == cat).count()
    }

    /// Category manager window: create / rename / reorder / delete shelves.
    fn ui_categories(&mut self, ctx: &egui::Context) {
        let mut open = self.show_cats;
        let mut delete_req: Option<i64> = None;
        let mut rename_req: Option<i64> = None;
        let mut move_req: Option<(i64, i64)> = None;
        egui::Window::new("Categories").open(&mut open).show(ctx, |ui| {
            ui.label("Series keep exactly one shelf. \"Uncategorised\" is built in and can hold series without a custom shelf.");
            ui.add_space(4.0);
            let cats = self.cats.clone();
            for (i, c) in cats.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.add_enabled(i > 0, egui::Button::new("↑")).on_hover_text("Move up").clicked() { move_req = Some((c.id, -1)); }
                    if ui.add_enabled(i + 1 < cats.len(), egui::Button::new("↓")).on_hover_text("Move down").clicked() { move_req = Some((c.id, 1)); }
                    if self.cat_rename.as_ref().map(|(id, _)| *id) == Some(c.id) {
                        let mut text = self.cat_rename.as_ref().unwrap().1.clone();
                        let r = ui.add(egui::TextEdit::singleline(&mut text).desired_width(180.0));
                        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        self.cat_rename = Some((c.id, text.clone()));
                        if ui.button("Save").clicked() || enter {
                            rename_req = Some(c.id);
                        }
                        if ui.button("Cancel").clicked() {
                            self.cat_rename = None;
                        }
                    } else {
                        ui.label(format!("{} ({})", c.name, self.lib_count(c.id)));
                        if ui.small_button("Rename").clicked() {
                            self.cat_rename = Some((c.id, c.name.clone()));
                        }
                        if self.cat_confirm_delete == Some(c.id) {
                            ui.label(RichText::new("Delete? Series move to Uncategorised.").color(Color32::LIGHT_RED));
                            if ui.small_button("Delete").clicked() { delete_req = Some(c.id); }
                            if ui.small_button("Keep").clicked() { self.cat_confirm_delete = None; }
                        } else if ui.small_button("Delete").clicked() {
                            self.cat_confirm_delete = Some(c.id);
                        }
                    }
                });
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.new_cat).hint_text("New category name…").desired_width(220.0));
                if ui.button("Create").clicked() && !self.new_cat.trim().is_empty() {
                    match self.db.create_category(&self.new_cat) {
                        Ok(_) => {
                            self.new_cat.clear();
                            self.refresh_lib();
                        }
                        Err(e) => self.toast = format!("Could not create category: {e}"),
                    }
                }
            });
        });
        self.show_cats = open;
        if let Some(id) = rename_req {
            let name = self.cat_rename.as_ref().map(|(_, t)| t.clone()).unwrap_or_default();
            self.cat_rename = None;
            if let Err(e) = self.db.rename_category(id, &name) {
                self.toast = format!("Could not rename category: {e}");
            }
            self.refresh_lib();
        }
        if let Some(id) = delete_req {
            self.cat_confirm_delete = None;
            self.db.delete_category(id);
            self.refresh_lib();
            self.toast = "Category deleted — its series moved to Uncategorised.".into();
        }
        if let Some((id, delta)) = move_req {
            self.db.move_category(id, delta);
            self.refresh_lib();
        }
    }

    /// Migration window: find the same series on another source and move to it.
    fn ui_migrate(&mut self, ctx: &egui::Context) {
        let mut open = self.migrate_open;
        let mut search_req: Option<(String, String)> = None;
        let mut do_migrate: Option<MangaEntry> = None;
        let from_title = self.db.manga(self.migrate_from).map(|m| m.title.clone()).unwrap_or_default();
        egui::Window::new("Migrate series").open(&mut open).show(ctx, |ui| {
            ui.label(format!("Move \"{from_title}\" to another source. Library membership, category, read progress, bookmarks, reader settings and tracker links carry over. Downloaded files stay under the old source folder."));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("To source:");
                let cur = self.migrate_source.clone();
                egui::ComboBox::from_id_source("migsrc")
                    .selected_text(self.sources.iter().find(|s| s.id == cur).map(|s| s.name.clone()).unwrap_or_else(|| cur.clone()))
                    .show_ui(ui, |ui| {
                        for s in &self.sources {
                            if ui.selectable_label(cur == s.id, format!("{} ({})", s.name, s.lang.to_uppercase())).clicked() {
                                self.migrate_source = s.id.clone();
                            }
                        }
                    });
                if ui.button("Search").clicked() {
                    search_req = Some((self.migrate_source.clone(), if self.migrate_query.trim().is_empty() { from_title.clone() } else { self.migrate_query.clone() }));
                }
            });
            ui.horizontal(|ui| {
                ui.label("Query:");
                ui.add(egui::TextEdit::singleline(&mut self.migrate_query).hint_text(&from_title).desired_width(300.0));
            });
            if self.migrate_loading { ui.spinner(); }
            let hits = self.migrate_hits.clone();
            for h in &hits {
                ui.horizontal(|ui| {
                    if ui.button("Migrate here").clicked() {
                        do_migrate = Some(h.clone());
                    }
                    ui.label(&h.title);
                    if !h.status.is_empty() { ui.weak(&h.status); }
                });
            }
        });
        self.migrate_open = open;
        if let Some((sid, q)) = search_req {
            self.migrate_loading = true;
            self.migrate_hits.clear();
            let Some(src) = self.source(&sid) else {
                self.migrate_loading = false;
                self.toast = "That source is not available right now.".into();
                return;
            };
            self.spawn(move || Msg::MigrateSearch(sid.clone(), q.clone(), src.search(&q, 1).map(|(items, _)| items)));
        }
        if let Some(entry) = do_migrate {
            let snapshot = self.db.chapters(self.migrate_from);
            match self.db.migrate_manga(self.migrate_from, &self.migrate_source.clone(), &entry.key) {
                Ok(new_id) => {
                    self.migrate_hits.clear();
                    let Some(m) = self.db.manga(new_id) else { return };
                    let Some(src) = self.source(&m.source) else { return };
                    let (mk, snap2) = (m.key.clone(), snapshot.clone());
                    self.migrate_from = new_id;
                    self.spawn(move || Msg::MigrateChapters(new_id, snap2, src.chapters(&mk)));
                    self.toast = "Migrating…".into();
                }
                Err(e) => self.toast = format!("Migration failed: {e}"),
            }
        }
    }

    /// Tracker link window: search a service, pick the right entry, link it.
    fn ui_tracker_link(&mut self, ctx: &egui::Context) {
        let mut open = self.tracker_open;
        let mut search_req: Option<(String, String)> = None;
        let mut link_req: Option<(String, String, String)> = None; // service, remote id, title
        let mut unlink_req: Option<String> = None;
        let title = self.db.manga(self.tracker_manga_id).map(|m| m.title).unwrap_or_default();
        egui::Window::new("Trackers").open(&mut open).show(ctx, |ui| {
            ui.label(RichText::new(format!("\"{title}\"")).strong());
            ui.label("Link this series to AniList/MyAnimeList so reading progress syncs there.");
            ui.add_space(4.0);
            for (svc, label) in crate::trackers::services() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(label).strong());
                    match self.db.tracker_link(self.tracker_manga_id, svc) {
                        Some((rid, rt)) => {
                            ui.label(format!("→ {rt} (#{rid})"));
                            if ui.small_button("Unlink").clicked() { unlink_req = Some(svc.to_string()); }
                        }
                        None => { ui.weak("not linked"); }
                    }
                });
                if self.tracker_tokens.get(svc).map(|t| !t.trim().is_empty()).unwrap_or(false) {
                    ui.horizontal(|ui| {
                        let mut sel = self.tracker_service == svc;
                        if ui.checkbox(&mut sel, format!("search on {label}")).changed() && sel {
                            self.tracker_service = svc.to_string();
                        }
                        if ui.button("Search").clicked() {
                            search_req = Some((svc.to_string(), if self.tracker_query.trim().is_empty() { title.clone() } else { self.tracker_query.clone() }));
                        }
                    });
                } else {
                    ui.weak("Add a token in Settings → Trackers first.");
                }
            }
            ui.horizontal(|ui| {
                ui.label("Query:");
                ui.add(egui::TextEdit::singleline(&mut self.tracker_query).hint_text(&title).desired_width(260.0));
            });
            if self.tracker_loading { ui.spinner(); }
            let hits = self.tracker_hits.clone();
            for h in &hits {
                ui.horizontal(|ui| {
                    if ui.button("Link").clicked() {
                        link_req = Some((self.tracker_service.clone(), h.id.clone(), h.title.clone()));
                    }
                    ui.label(&h.title);
                    if h.chapters > 0 { ui.weak(format!("({} ch)", h.chapters)); }
                    ui.weak(format!("#{}", h.id));
                });
            }
        });
        self.tracker_open = open;
        if let Some((svc, q)) = search_req {
            self.tracker_loading = true;
            self.tracker_hits.clear();
            let token = self.tracker_tokens.get(&svc).cloned().unwrap_or_default();
            self.spawn(move || Msg::TrackerSearch(svc.clone(), q.clone(), crate::trackers::search(&svc, &token, &q)));
        }
        if let Some((svc, rid, rt)) = link_req {
            self.db.set_tracker_link(self.tracker_manga_id, &svc, &rid, &rt);
            self.tracker_hits.clear();
            self.toast = format!("Linked to {rt} on {svc}");
            self.push_tracker_progress(self.tracker_manga_id);
        }
        if let Some(svc) = unlink_req {
            self.db.clear_tracker_link(self.tracker_manga_id, &svc);
            self.toast = format!("Unlinked from {svc}");
        }
    }

    /// Prompt shown after clicking an author/artist/genre on the manga page:
    /// search the library, or run the regular all-source global search.
    fn ui_meta_search(&mut self, ctx: &egui::Context) {
        let Some((term, _sid)) = self.meta_search.clone() else { return };
        let mut open = true;
        let mut lib = false;
        let mut glob = false;
        egui::Window::new("Search").open(&mut open).show(ctx, |ui| {
            ui.label(format!("Search for \"{term}\""));
            ui.add_space(4.0);
            if ui.button("🔍 Search in library").clicked() { lib = true; }
            if ui.button("🌐 Global search (all sources)").clicked() { glob = true; }
        });
        if !open {
            self.meta_search = None;
        }
        if lib {
            self.meta_search = None;
            self.search_library_term(&term);
        } else if glob {
            self.meta_search = None;
            self.open_global_search(&term);
        }
    }

    /// Opens the all-source Global Search window pre-filled and running for `term`.
    /// This is the same search used from Browse (every installed source + MangaDex).
    fn open_global_search(&mut self, term: &str) {
        self.global_query = term.to_string();
        self.global_search_open = true;
        self.run_global_search_now();
    }

    /// Starts the all-source global search for the current `global_query`.
    fn run_global_search_now(&mut self) {
        let q = self.global_query.trim().to_string();
        if q.is_empty() {
            self.global_loading = false;
            return;
        }
        self.global_results.clear();
        let mut jobs: Vec<SourceInfo> = self.sources.iter().filter(|s| s.id != "mangadex").cloned().collect();
        jobs.push(SourceInfo { id: "mangadex".into(), name: "MangaDex".into(), lang: "en".into(), latest: true, nsfw: false });
        self.global_pending = jobs.len();
        self.global_loading = true;
        for s in jobs {
            let Some(src) = self.source(&s.id) else { self.global_pending = self.global_pending.saturating_sub(1); continue };
            let (name, tx2, q2) = (s.name.clone(), self.tx.clone(), q.clone());
            std::thread::spawn(move || {
                let r = src.search(&q2, 1).map(|(items, _)| items).unwrap_or_default();
                let _ = tx2.send(Msg::GlobalSearchHit(name.clone(), r));
            });
        }
        if self.global_pending == 0 { self.global_loading = false; }
    }

    fn refresh_hidden(&mut self) {
        self.hidden_items = if self.hidden_unlocked { self.db.hidden_library() } else { vec![] };
    }

    /// Re-locks the Hidden section and drops everything it revealed. Closing the app
    /// locks it again too — the unlocked state is memory-only and never persisted.
    fn lock_hidden(&mut self) {
        self.hidden_unlocked = false;
        self.hidden_pin_input.clear();
        self.hidden_confirm.clear();
        self.hidden_error.clear();
        self.hidden_items.clear();
        if self.tab == Tab::Hidden {
            self.tab = Tab::Library;
        }
        let viewing_hidden = self.manga.as_ref().map(|m| m.hidden).unwrap_or(false);
        if viewing_hidden && self.screen != Screen::Main {
            self.reader = None;
            self.screen = Screen::Main;
            self.tab = Tab::Library;
        }
        self.refresh_lib();
    }

    fn ui_hidden(&mut self, ui: &mut egui::Ui) {
        if !self.db.has_hidden_pin() {
            // First use: choose a PIN.
            ui.heading("Hidden");
            ui.separator();
            ui.label("This section stores series you've hidden — they disappear from the Library, History and Browse, but nothing on disk changes (download folders and filenames stay exactly as they are).");
            ui.label("Set a PIN/passphrase to lock it. You'll enter it every time you open Hidden, and closing the app locks it again.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label("PIN:");
                ui.add(egui::TextEdit::singleline(&mut self.hidden_pin_input).password(true).desired_width(220.0));
            });
            ui.horizontal(|ui| {
                ui.label("Again:");
                ui.add(egui::TextEdit::singleline(&mut self.hidden_confirm).password(true).desired_width(220.0));
            });
            if !self.hidden_error.is_empty() {
                ui.colored_label(Color32::LIGHT_RED, &self.hidden_error);
            }
            if ui.button("Set PIN and unlock").clicked() {
                if self.hidden_pin_input.trim().is_empty() {
                    self.hidden_error = "PIN must not be empty.".into();
                } else if self.hidden_pin_input != self.hidden_confirm {
                    self.hidden_error = "PINs don't match.".into();
                } else {
                    self.db.set_hidden_pin(self.hidden_pin_input.trim());
                    self.hidden_unlocked = true;
                    self.hidden_pin_input.clear();
                    self.hidden_confirm.clear();
                    self.hidden_error.clear();
                    self.refresh_hidden();
                    self.toast = "Hidden section unlocked".into();
                }
            }
            ui.weak("If you forget this PIN there is no recovery — hidden series stay hidden. Choose something you'll remember.");
            return;
        }
        if !self.hidden_unlocked {
            ui.heading("Hidden");
            ui.separator();
            ui.label("Locked. Enter your PIN to view hidden series.");
            let mut unlock = false;
            ui.horizontal(|ui| {
                ui.label("PIN:");
                let r = ui.add(egui::TextEdit::singleline(&mut self.hidden_pin_input).password(true).desired_width(220.0));
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    unlock = true;
                }
                if ui.button("Unlock").clicked() {
                    unlock = true;
                }
            });
            if unlock {
                if self.db.verify_hidden_pin(self.hidden_pin_input.trim()) {
                    self.hidden_unlocked = true;
                    self.hidden_pin_input.clear();
                    self.hidden_error.clear();
                    self.refresh_hidden();
                } else {
                    self.hidden_error = "Wrong PIN.".into();
                }
            }
            if !self.hidden_error.is_empty() {
                ui.colored_label(Color32::LIGHT_RED, &self.hidden_error);
            }
            ui.weak("Closing the app locks this section again. There is no PIN recovery.");
            return;
        }
        ui.horizontal(|ui| {
            ui.heading("Hidden");
            if ui.button("🔒 Lock").on_hover_text("Lock now (closing the app locks it too)").clicked() {
                self.lock_hidden();
                return;
            }
        });
        ui.separator();
        if self.hidden_items.is_empty() {
            ui.label("Nothing hidden yet. Open a series and press 🙈 Hide to put it here.");
            return;
        }
        ui.label(format!("{} hidden series", self.hidden_items.len()));
        let cells: Vec<_> = self.hidden_items.iter().map(|m| (m.cover.clone(), m.title.clone(), m.unread, false, None)).collect();
        let mut hit = None;
        egui::ScrollArea::vertical().show(ui, |ui| hit = self.grid(ui, &cells));
        if let Some(i) = hit {
            let id = self.hidden_items[i].id;
            self.open_manga(id, Screen::Main);
        }
    }

    fn ui_recents(&mut self, ui: &mut egui::Ui) {
        ui.heading("Recents");
        ui.separator();
        let since = self.db.setting("last_library_update").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
        let rows = self.db.recents(since);
        let mut open: Option<i64> = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            for kind in ["new", "continue", "added"] {
                let label = match kind { "new" => "New chapters", "continue" => "Continue reading", _ => "Recently added" };
                let items: Vec<_> = rows.iter().filter(|r| r.kind == kind).cloned().collect();
                if items.is_empty() { continue; }
                ui.label(RichText::new(label).strong());
                ui.add_space(6.0);
                // Cover-card grid, matching the Library/Browse grid. Each card's
                // subtitle (directly under its title) carries that item's chapter
                // label and date, e.g. "Chapter 12 · 2024-02-29".
                let cells: Vec<_> = items
                    .iter()
                    .map(|r| {
                        (
                            r.cover.clone(),
                            r.title.clone(),
                            0,
                            false,
                            Some(format!("{} · {}", r.label, fmt_date(r.when))),
                        )
                    })
                    .collect();
                let mut hit = None;
                hit = self.grid(ui, &cells);
                if let Some(i) = hit {
                    open = Some(items[i].manga_id);
                }
                ui.add_space(14.0);
            }
            if rows.is_empty() { ui.label("Nothing recent yet — update your library or start reading something."); }
        });
        if let Some(id) = open { self.open_manga(id, Screen::Main); }
    }

    fn ui_stats(&mut self, ui: &mut egui::Ui) {
        ui.heading("Stats");
        ui.separator();
        let mut s = self.db.stats();
        let root = PathBuf::from(&self.dl_dir);
        s.downloaded_chapters = crate::downloads::scan_downloaded_series(&root).iter().map(|x| x.chapters as i64).sum();
        let row = |ui: &mut egui::Ui, k: &str, v: i64| { ui.horizontal(|ui| { ui.label(k); ui.strong(v.to_string()); }); };
        row(ui, "Series in library", s.series);
        row(ui, "Chapters read", s.chapters_read);
        row(ui, "Chapters total", s.chapters_total);
        row(ui, "Unread chapters", s.unread);
        row(ui, "Bookmarked chapters", s.bookmarks);
        row(ui, "Downloaded chapters on disk", s.downloaded_chapters);
        row(ui, "Categories", s.categories);
        row(ui, "Tracker links", s.trackers_linked);
        if s.chapters_total > 0 {
            let pct = (s.chapters_read as f32 / s.chapters_total as f32 * 100.0).round();
            ui.label(format!("{pct:.0}% of chapters read"));
        }
    }

    fn ui_global_search(&mut self, ctx: &egui::Context) {
        let mut open = self.global_search_open;
        let mut run = false;
        let mut go: Option<(String, MangaEntry)> = None;
        egui::Window::new("Global search").open(&mut open).default_width(560.0).show(ctx, |ui| {
            ui.label("Search the same term in every installed source at once (plus MangaDex). Results are grouped by source.");
            ui.horizontal(|ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut self.global_query).hint_text("Title, author or tag…").desired_width(340.0));
                if ui.button("Search all sources").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))) { run = true; }
                if self.global_loading { ui.spinner(); }
            });
            ui.separator();
            egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                let mut last_src = String::new();
                for (src, e) in self.global_results.clone() {
                    if src != last_src { ui.label(RichText::new(&src).strong()); last_src = src.clone(); }
                    ui.horizontal(|ui| {
                        if ui.button("Open").clicked() { go = Some((src.clone(), e.clone())); }
                        ui.label(&e.title);
                        if !e.genres.is_empty() { ui.weak(e.genres.join(", ")); }
                    });
                }
                if self.global_results.is_empty() && !self.global_loading { ui.weak("No results yet."); }
            });
        });
        self.global_search_open = open;
        if run {
            self.run_global_search_now();
        }
        if let Some((src_name, entry)) = go {
            self.global_search_open = false;
            let info = self.sources.iter().find(|s| s.name == src_name).cloned().or_else(|| {
                if src_name == "MangaDex" { Some(SourceInfo { id: "mangadex".into(), name: "MangaDex".into(), lang: "en".into(), latest: true, nsfw: false }) } else { None }
            });
            if let Some(info) = info {
                self.cur_source = Some(info);
                self.screen = Screen::Main;
                self.tab = Tab::Browse;
                self.browse_tab = BrowseTab::Sources;
                let sid = self.cur_source.as_ref().unwrap().id.clone();
                if let Ok(id) = self.db.upsert_manga(&sid, &entry) { self.open_manga(id, Screen::Main); }
            } else {
                self.toast = format!("Source \"{src_name}\" is no longer available.");
            }
        }
    }

    fn ui_history(&mut self, ui: &mut egui::Ui) {
        ui.heading("History");
        ui.separator();
        let rows = self.history.clone();
        let mut open = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            for r in &rows {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(50.0, 72.0), Sense::hover());
                    ui.painter().rect_filled(rect, 4.0, Color32::from_gray(40));
                    if let Some(t) = r.cover.as_ref().and_then(|u| self.tex(u, true)) {
                        ui.painter().image(t.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                    }
                    ui.vertical(|ui| {
                        if ui.link(RichText::new(&r.title).strong()).clicked() {
                            open = Some(r.manga_id);
                        }
                        ui.label(format!("{} — {}", r.chapter, fmt_date(r.read_at)));
                    });
                });
                ui.add_space(4.0);
            }
            if rows.is_empty() {
                ui.label("Nothing read yet.");
            }
        });
        if let Some(id) = open {
            self.open_manga(id, Screen::Main);
        }
    }

    fn ui_server_banner(&mut self, ui: &mut egui::Ui) {
        if !self.manage_server {
            return;
        }
        match self.srv.status() {
            SrvStatus::Running => return,
            SrvStatus::NotInstalled => {
                ui.group(|ui| {
                    ui.label(RichText::new("Set up extensions").strong());
                    ui.label("Tachiyomi extensions run through a helper called Suwayomi-Server. The app can download it once (about 330 MB) and then runs it silently in the background — nothing else to install or open.");
                    if ui.button("Download and set up extensions").clicked() {
                        self.srv.install();
                    }
                });
            }
            SrvStatus::Installing { msg, frac } => {
                ui.add(egui::ProgressBar::new(frac).text(msg).desired_width(420.0));
            }
            SrvStatus::Stopped => {
                ui.horizontal(|ui| {
                    ui.label("The extension server is stopped.");
                    if ui.button("Start").clicked() { self.srv.start(); }
                });
            }
            SrvStatus::Starting => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Starting the extension server… the first start can take a minute.");
                });
            }
            SrvStatus::Failed(e) => {
                ui.colored_label(Color32::LIGHT_RED, e);
                if ui.button("Try again").clicked() {
                    if self.srv.installed() { self.srv.start(); } else { self.srv.install(); }
                }
            }
        }
        ui.separator();
    }

    fn ui_browse(&mut self, ui: &mut egui::Ui) {
        if self.cur_source.is_some() {
            self.ui_listing(ui);
            return;
        }
        ui.horizontal(|ui| {
            ui.heading("Browse");
            ui.selectable_value(&mut self.browse_tab, BrowseTab::Sources, "Sources");
            if ui.selectable_value(&mut self.browse_tab, BrowseTab::Extensions, "Extensions").clicked() && self.exts.is_empty() && !self.exts_loading {
                self.load_exts();
            }
            if ui.button("⟳").on_hover_text("Reload from server").clicked() {
                self.retry_failed_images();
                self.load_sources();
                if self.browse_tab == BrowseTab::Extensions { self.load_exts(); }
            }
            if ui.button("🌐 Global search").on_hover_text("Search the same term in every installed source at once").clicked() {
                self.global_search_open = true;
            }
        });
        ui.separator();
        self.ui_server_banner(ui);
        match self.browse_tab {
            BrowseTab::Sources => {
                let langs: std::collections::BTreeSet<String> = self.sources.iter().map(|s| s.lang.clone()).filter(|l| l != "all").collect();
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.source_filter).hint_text("Filter sources…"));
                    let before = self.src_lang.clone();
                    egui::ComboBox::from_id_source("srclang")
                        .selected_text(if self.src_lang == "*" { "All languages".to_string() } else { self.src_lang.to_uppercase() })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.src_lang, "*".to_string(), "All languages");
                            for l in &langs { ui.selectable_value(&mut self.src_lang, l.clone(), l.to_uppercase()); }
                        });
                    if before != self.src_lang { self.db.set_setting("src_lang", &self.src_lang); }
                    if self.sources_loading { ui.spinner(); }
                });
                if self.sources.len() <= 1 && !self.sources_loading && self.server_ready() {
                    ui.weak("No extensions installed yet — open the Extensions tab and install some.");
                }
                let f = self.source_filter.to_lowercase();
                let lang = self.src_lang.clone();
                let list: Vec<SourceInfo> = self.sources.iter()
                    .filter(|s| (lang == "*" || s.lang == lang || s.lang == "all" || s.lang == "local") && (f.is_empty() || s.name.to_lowercase().contains(&f)))
                    .cloned().collect();
                let mut pick = None;
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for s in &list {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(s.lang.to_uppercase()).monospace().weak());
                            if ui.link(RichText::new(&s.name).size(15.0)).clicked() {
                                pick = Some(s.clone());
                            }
                            if s.nsfw { ui.colored_label(Color32::LIGHT_RED, "18+"); }
                        });
                    }
                });
                if let Some(s) = pick { self.open_source(s); }
            }
            BrowseTab::Extensions => {
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.ext_filter).hint_text("Filter extensions (name or language)…"));
                    if self.exts_loading { ui.spinner(); }
                });
                let f = self.ext_filter.to_lowercase();
                let list: Vec<ExtInfo> = self.exts.iter().filter(|e| f.is_empty() || e.name.to_lowercase().contains(&f) || e.lang.to_lowercase() == f).cloned().collect();
                let mut act: Option<(String, &'static str)> = None;
                let row_h = ui.spacing().interact_size.y;
                egui::ScrollArea::vertical().show_rows(ui, row_h, list.len(), |ui, range| {
                    for e in &list[range] {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(e.lang.to_uppercase()).monospace().weak());
                            ui.label(RichText::new(&e.name).strong());
                            ui.weak(&e.version);
                            if e.nsfw { ui.colored_label(Color32::LIGHT_RED, "18+"); }
                            if e.obsolete { ui.colored_label(Color32::YELLOW, "obsolete"); }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if self.ext_busy.contains(&e.pkg) {
                                    ui.spinner();
                                } else if e.installed {
                                    if ui.button("Uninstall").clicked() { act = Some((e.pkg.clone(), "uninstall")); }
                                    if e.has_update && ui.button("Update").clicked() { act = Some((e.pkg.clone(), "update")); }
                                } else if ui.button("Install").clicked() {
                                    act = Some((e.pkg.clone(), "install"));
                                }
                            });
                        });
                    }
                });
                if list.is_empty() && !self.exts_loading && self.server_ready() {
                    ui.weak("No extensions listed yet — press ⟳ above.");
                }
                if self.server_ready() {
                    self.ui_extension_repos(ui);
                }
                if let Some((pkg, a)) = act {
                    self.ext_busy.push(pkg.clone());
                    let base = self.base();
                    self.spawn(move || Msg::ExtDone(pkg.clone(), suwayomi::extension_action(&base, &pkg, a)));
                }
            }
        }
    }

    /// Extension repository (store) management, shared by Browse → Extensions and
    /// Settings: list, add by URL, remove, and refresh the extension list.
    fn ui_extension_repos(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.label(RichText::new("Extension repositories").strong());
        ui.label("Repositories are where extensions come from. Removing one also removes its extensions from the list.");
        let mut remove: Option<String> = None;
        for st in &self.stores {
            ui.horizontal(|ui| {
                ui.label(&st.name);
                ui.weak(&st.url);
                if ui.small_button("Remove").clicked() { remove = Some(st.url.clone()); }
            });
        }
        if self.stores.is_empty() {
            ui.weak("No repositories yet — add one below.");
        }
        let mut add = false;
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.store_input).hint_text("Repository index URL (index.min.json)").desired_width(420.0));
            if ui.button("Add").clicked() && !self.store_input.trim().is_empty() { add = true; }
            if ui.button("Refresh extension list").on_hover_text("Re-read every repository").clicked() {
                self.load_exts();
                self.load_stores();
            }
        });
        if add {
            let (base, url) = (self.base(), self.store_input.trim().to_string());
            self.store_input.clear();
            self.spawn(move || Msg::StoreDone(suwayomi::add_store(&base, &url)));
        }
        if let Some(url) = remove {
            let base = self.base();
            self.spawn(move || Msg::StoreDone(suwayomi::remove_store(&base, &url)));
        }
    }

    fn ui_listing(&mut self, ui: &mut egui::Ui) {
        let info = self.cur_source.clone().unwrap();
        let mut refetch = false;
        ui.horizontal(|ui| {
            if ui.button("← Sources").clicked() {
                self.cur_source = None;
                self.results.clear();
                self.list_req += 1;
                return;
            }
            ui.heading(&info.name);
            if ui.selectable_label(self.mode == Mode::Popular, "Popular").clicked() { self.mode = Mode::Popular; refetch = true; }
            if info.latest && ui.selectable_label(self.mode == Mode::Latest, "Latest").clicked() { self.mode = Mode::Latest; refetch = true; }
            let te = ui.add(egui::TextEdit::singleline(&mut self.query).hint_text("Search…").desired_width(240.0));
            if (te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))) || ui.button("🔍").clicked() {
                if !self.query.trim().is_empty() { self.mode = Mode::Search; refetch = true; }
            }
            if self.list_loading { ui.spinner(); }
        });
        if refetch { self.fetch_list(true); }
        ui.separator();
        if let Some(e) = &self.list_err {
            ui.colored_label(Color32::LIGHT_RED, format!("Error: {e}"));
        }
        // Mark results already in the library (one set lookup per page, built once).
        let lib_keys = self.db.library_keys();
        let cells: Vec<_> = self
            .results
            .iter()
            .map(|m| (m.cover.clone(), m.title.clone(), 0, lib_keys.contains(&canonical_key(&info.id, &m.title)), None))
            .collect();
        let mut hit = None;
        let mut more = false;
        egui::ScrollArea::vertical().show(ui, |ui| {
            hit = self.grid(ui, &cells);
            if self.has_next && !self.list_loading {
                ui.add_space(8.0);
                if ui.button("Load more").clicked() { more = true; }
            }
        });
        if more { self.fetch_list(false); }
        if let Some(i) = hit {
            let e = self.results[i].clone();
            self.open_entry(&e);
        }
    }

    fn ui_manga(&mut self, ui: &mut egui::Ui) {
        let Some(m) = self.manga.clone() else { self.screen = Screen::Main; return };
        let mut read_idx = None;
        ui.horizontal(|ui| {
            if ui.button("← Back").clicked() {
                self.screen = self.back_to;
                self.refresh_lib();
            }
            if self.manga_loading { ui.spinner(); }
        });
        ui.separator();
        ui.horizontal_top(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(170.0, 250.0), Sense::hover());
            ui.painter().rect_filled(rect, 6.0, Color32::from_gray(40));
            if let Some(t) = m.cover.as_ref().and_then(|u| self.tex(u, true)) {
                ui.painter().image(t.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            ui.vertical(|ui| {
                ui.heading(&m.title);
                // Clickable credits/tags: choose Library search or a global search on
                // the source this series came from.
                let people = credited_people(&m.author, &m.artist);
                if !people.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Author:");
                        for p in &people {
                            if ui.link(RichText::new(p).strong()).on_hover_text("Search for this author…").clicked() {
                                self.meta_search = Some((p.clone(), m.source.clone()));
                            }
                        }
                    });
                }
                if !m.status.is_empty() { ui.label(format!("Status: {}", m.status)); }
                let tags = genre_tags(&m.genres);
                if !tags.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        for t in &tags {
                            if ui.link(RichText::new(t).weak()).on_hover_text("Search for this tag…").clicked() {
                                self.meta_search = Some((t.clone(), m.source.clone()));
                            }
                            ui.label(",");
                        }
                    });
                }
                ui.horizontal(|ui| {
                    let label = if m.hidden { "🙈 Hidden" } else if m.favorite { "★ In library" } else { "☆ Add to library" };
                    if ui.button(label).clicked() {
                        self.db.set_favorite(m.id, !m.favorite);
                        self.manga = self.db.manga(m.id);
                        self.refresh_lib();
                    }
                    if m.favorite && !m.hidden {
                        ui.menu_button("Remove…", |ui| {
                            if ui.button("Remove from library").on_hover_text("Keeps downloaded files; you can undo right after").clicked() {
                                ui.close_menu();
                                self.db.set_favorite(m.id, false);
                                self.undo_remove = Some((m.id, false));
                                self.manga = self.db.manga(m.id);
                                self.refresh_lib();
                                self.toast = "Removed from library — press Undo below to bring it back".into();
                            }
                            if ui.button("Remove + delete downloads").on_hover_text("Also deletes this series' folder under the downloads folder. Undo restores the library entry (files stay deleted)").clicked() {
                                ui.close_menu();
                                if let Some(dir) = self.manga_dl_dir(&m) {
                                    let _ = std::fs::remove_dir_all(&dir);
                                }
                                self.db.set_favorite(m.id, false);
                                self.undo_remove = Some((m.id, true));
                                self.manga = self.db.manga(m.id);
                                self.refresh_lib();
                                self.toast = "Removed from library and downloads deleted — Undo restores the entry only".into();
                            }
                        });
                    }
                    if ui.button("⟳ Refresh").on_hover_text("Re-fetch details, cover and chapters").clicked() { self.fetch_manga(m.id, true); }
                    if let Some(i) = self.mchapters.iter().rposition(|c| !c.read) {
                        let any_progress = self.mchapters.iter().any(|c| c.read);
                        if ui.button(if any_progress { "▶ Resume" } else { "▶ Start reading" }).clicked() { read_idx = Some(i); }
                    }
                    ui.menu_button("Download", |ui| {
                        let oldest_first: Vec<Chapter> = self.mchapters.iter().rev().filter(|c| !c.read).cloned().collect();
                        let mut pick: Option<Vec<Chapter>> = None;
                        if ui.button("Next unread chapter").clicked() { pick = Some(oldest_first.iter().take(1).cloned().collect()); }
                        if ui.button("Next 5 unread").clicked() { pick = Some(oldest_first.iter().take(5).cloned().collect()); }
                        if ui.button("Next 10 unread").clicked() { pick = Some(oldest_first.iter().take(10).cloned().collect()); }
                        if ui.button("All unread").clicked() { pick = Some(oldest_first.clone()); }
                        if ui.button("All chapters").clicked() { pick = Some(self.mchapters.iter().rev().cloned().collect()); }
                        if let Some(p) = pick { ui.close_menu(); self.queue_download(p); }
                    });
                    let mut ad = self.db.manga_auto_download(m.id);
                    if ui.checkbox(&mut ad, "Auto-download new chapters").on_hover_text("Queue chapters as they appear during Library → Update library (Settings → Downloads must also be on)").changed() {
                        self.db.set_manga_auto_download(m.id, ad);
                        self.toast = if ad { "Auto-download on for this series".into() } else { "Auto-download off for this series".into() };
                    }
                    if ui.button("Mark all read").clicked() {
                        self.db.mark_all(m.id, true);
                        self.mchapters = self.db.chapters(m.id);
                        self.refresh_lib();
                    }
                    // Hide/unhide: flag-only — downloads on disk are never touched.
                    if m.hidden {
                        if ui.button("🙈 Unhide").on_hover_text("Move this series back to the Library (downloads unchanged)").clicked() {
                            self.db.set_hidden(m.id, false);
                            self.manga = self.db.manga(m.id);
                            self.refresh_lib();
                            self.refresh_hidden();
                            self.toast = "Series unhidden — back in your Library".into();
                        }
                    } else {
                        let tip = if self.db.has_hidden_pin() {
                            "Hide this series in the locked Hidden section (it vanishes from Library, History and Browse; downloads are never touched)"
                        } else {
                            "Hide this series (set a PIN in the Hidden tab first — hiding without one would lock it away with no way back)"
                        };
                        if ui.add_enabled(self.db.has_hidden_pin(), egui::Button::new("🙈 Hide")).on_hover_text(tip).clicked() {
                            self.db.set_hidden(m.id, true);
                            self.refresh_lib();
                            self.refresh_hidden();
                            self.toast = "Series hidden — find it in the Hidden section (downloads unchanged)".into();
                            self.screen = Screen::Main;
                            self.tab = if self.hidden_unlocked { Tab::Hidden } else { Tab::Library };
                            return;
                        }
                    }
                });
                egui::ScrollArea::vertical().id_source("desc").max_height(130.0).show(ui, |ui| ui.label(&m.description));
                // Per-series reader settings: visible here (not only inside the reader)
                // and resettable without opening a chapter first.
                let custom = self.db.manga_reader(m.id);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Reader:").strong());
                    match &custom {
                        Some((md, rtl, dual)) => {
                            ui.weak(format!(
                                "{} · {}{} (custom)",
                                if md == "webtoon" { "Webtoon" } else { "Paged" },
                                if *rtl && md != "webtoon" { "right-to-left · " } else { "" },
                                if *dual && md != "webtoon" { "two pages" } else { "" }
                            ));
                            if ui.small_button("Reset").on_hover_text("Back to the defaults from Settings").clicked() {
                                self.db.clear_manga_reader(m.id);
                                self.toast = "Reader settings reset to defaults for this series".into();
                            }
                        }
                        None => {
                            ui.weak(format!(
                                "{} (defaults{})",
                                if self.default_mode == ReadMode::Webtoon { "Webtoon" } else { "Paged" },
                                if self.default_mode == ReadMode::Webtoon { "" } else if self.default_rtl || self.default_dual { " · " } else { "" }
                            ));
                            ui.weak("change inside the reader to remember them for this series only");
                        }
                    }
                });
                ui.horizontal(|ui| {
                    if ui.small_button("Migrate…").on_hover_text("Move this series to another source, carrying your progress over").clicked() {
                        self.migrate_from = m.id;
                        self.migrate_open = true;
                        self.migrate_hits.clear();
                        self.migrate_query.clear();
                        if m.source != "mangadex" {
                            self.migrate_source = "mangadex".into();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Trackers:");
                    let mid = m.id;
                    for (svc, label) in crate::trackers::services() {
                        match self.db.tracker_link(mid, svc) {
                            Some((rid, rt)) => {
                                let tip = match self.tracker_status.get(&mid).and_then(|s| s.get(svc)) {
                                    Some(p) => format!("{label}: {rt} (#{rid}) — {} chapters read on the tracker", p.chapters_read),
                                    None => format!("{label}: {rt} (#{rid})"),
                                };
                                ui.weak(label).on_hover_text(tip);
                            }
                            None => {
                                ui.weak(format!("{label}: —"));
                            }
                        }
                    }
                    if ui.small_button("Manage…").on_hover_text("Link/unlink AniList / MyAnimeList").clicked() {
                        self.tracker_manga_id = mid;
                        self.tracker_open = true;
                        self.tracker_hits.clear();
                        self.tracker_query.clear();
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Category:");
                    let cur = self.db.manga_category(m.id);
                    let mut pick = None;
                    egui::ComboBox::from_id_source("mangacat")
                        .selected_text(self.category_label(cur))
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(cur == 0, "Uncategorised").clicked() { pick = Some(0); }
                            for c in self.cats.clone() {
                                if ui.selectable_label(cur == c.id, &c.name).clicked() { pick = Some(c.id); }
                            }
                        });
                    if let Some(nc) = pick {
                        self.db.set_manga_category(m.id, nc);
                        self.refresh_lib();
                    }
                    if ui.small_button("Manage…").on_hover_text("Create, rename, reorder or delete categories").clicked() {
                        self.show_cats = true;
                    }
                });
            });
        });
        ui.separator();
        let bookmarked_count = self.mchapters.iter().filter(|c| c.bookmark).count();
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{} chapters", self.mchapters.len())).strong());
            ui.checkbox(&mut self.ch_bookmarked_only, format!("🔖 Bookmarked only ({bookmarked_count})"));
        });
        let chs = displayed_chapters(&self.mchapters, self.ch_bookmarked_only);
        let mut toggle = None;
        let mut prev: Option<(usize, bool)> = None;
        let mut dl: Option<Chapter> = None;
        let mut del: Option<Chapter> = None;
        let mut bkm: Option<(i64, bool)> = None;
        egui::ScrollArea::vertical().id_source("chapters").show(ui, |ui| {
            if chs.is_empty() {
                ui.weak(if self.ch_bookmarked_only { "No bookmarked chapters yet — click 🔖 next to one." } else { "No chapters." });
            }
            for (i, c) in &chs {
                ui.horizontal(|ui| {
                    let i = *i;
                    if ui.small_button(if c.bookmark { "🔖" } else { "🏷" })
                        .on_hover_text(if c.bookmark { "Bookmarked — click to remove" } else { "Bookmark this chapter" })
                        .clicked() {
                        bkm = Some((c.id, !c.bookmark));
                    }
                    let mut txt = RichText::new(&c.name);
                    if c.read { txt = txt.weak(); }
                    if ui.link(txt).clicked() { read_idx = Some(i); }
                    if !c.scanlator.is_empty() { ui.weak(format!("· {}", c.scanlator)); }
                    if c.last_page > 0 && !c.read { ui.weak(format!("· page {}", c.last_page + 1)); }
                    if c.bookmark { ui.colored_label(Color32::from_rgb(240, 180, 60), "🔖"); }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button("More", |ui| {
                            if ui.button(if c.read { "Mark as unread" } else { "Mark as read" }).clicked() { toggle = Some((c.id, !c.read)); ui.close_menu(); }
                            if ui.button(if c.bookmark { "Remove bookmark" } else { "Bookmark" }).clicked() { bkm = Some((c.id, !c.bookmark)); ui.close_menu(); }
                            if ui.button("Mark previous as read").on_hover_text("Marks every older chapter as read").clicked() { prev = Some((i, true)); ui.close_menu(); }
                            if ui.button("Mark previous as unread").on_hover_text("Marks every older chapter as unread").clicked() { prev = Some((i, false)); ui.close_menu(); }
                            let mut ad = self.db.manga_auto_download(m.id);
                            if ui.checkbox(&mut ad, "Auto-download new chapters for this series").clicked() {
                                self.db.set_manga_auto_download(m.id, ad);
                                self.toast = if ad {
                                    "Auto-download on for this series (Settings → Downloads must also be on)".into()
                                } else {
                                    "Auto-download off for this series".into()
                                };
                                ui.close_menu();
                            }
                        });
                        ui.weak(fmt_date(c.date));
                        if self.downloaded.contains(&c.id) {
                            if ui.small_button("Delete").clicked() { del = Some(c.clone()); }
                            ui.colored_label(Color32::from_rgb(90, 200, 120), "Downloaded");
                        } else if let Some(j) = self.dl_queue.iter().find(|j| j.chapter_id == c.id) {
                            match &j.state {
                                DlState::Queued => { ui.weak("Queued"); }
                                DlState::Running => { ui.weak(format!("{}/{}", j.prog.done.load(AO::SeqCst), j.prog.total.load(AO::SeqCst))); }
                                DlState::Failed(_) => { ui.colored_label(Color32::LIGHT_RED, "Failed"); }
                            }
                        } else if ui.small_button("Download").clicked() {
                            dl = Some(c.clone());
                        }
                    });
                });
            }
        });
        if let Some((id, r)) = toggle {
            self.db.mark_read(id, r);
            self.mchapters = self.db.chapters(m.id);
            self.refresh_lib();
        }
        if let Some((i, read)) = prev {
            let ids = previous_ids(&self.mchapters, i);
            self.db.mark_ids(&ids, read);
            self.mchapters = self.db.chapters(m.id);
            self.refresh_lib();
            self.toast = format!("Marked {} previous chapter(s) as {}", ids.len(), if read { "read" } else { "unread" });
        }
        if let Some(c) = dl { self.queue_download(vec![c]); }
        if let Some(c) = del { self.delete_download(&c); }
        if let Some((id, bm)) = bkm {
            self.db.set_bookmark(id, bm);
            self.mchapters = self.db.chapters(m.id);
        }
        if let Some(i) = read_idx { self.open_reader(i); }
    }

    fn ui_downloads(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Downloads");
            let label = if self.dl_paused { "Resume" } else { "Pause" };
            if ui.button(label).clicked() { self.set_paused(!self.dl_paused); }
            if ui.button("Cancel all").clicked() {
                let ids: Vec<u64> = self.dl_queue.iter().map(|j| j.id).collect();
                for id in ids { self.cancel_download(id); }
            }
        });
        ui.label(format!("Saving to: {}", self.dl_dir));
        ui.separator();
        if self.dl_queue.is_empty() { ui.weak("No active downloads."); }
        let mut cancel = None;
        let mut retry = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            for j in &self.dl_queue {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new(&j.manga_title).strong());
                        ui.label(&j.chapter_name);
                        match &j.state {
                            DlState::Queued => { ui.weak(if self.dl_paused { "Paused" } else { "Waiting…" }); }
                            DlState::Running => {
                                let (d, t) = (j.prog.done.load(AO::SeqCst), j.prog.total.load(AO::SeqCst));
                                ui.add(egui::ProgressBar::new(if t == 0 { 0.0 } else { d as f32 / t as f32 }).text(format!("{d}/{t} pages")).desired_width(260.0));
                            }
                            DlState::Failed(e) => { ui.colored_label(Color32::LIGHT_RED, format!("Failed: {e}")); }
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Cancel").clicked() { cancel = Some(j.id); }
                        if matches!(j.state, DlState::Failed(_)) && ui.button("Retry").clicked() { retry = Some(j.id); }
                    });
                });
                ui.separator();
            }
        });
        if let Some(id) = cancel { self.cancel_download(id); }
        if let Some(id) = retry {
            if let Some(j) = self.dl_queue.iter_mut().find(|j| j.id == id) { j.state = DlState::Queued; j.prog = Arc::new(Progress::default()); }
            self.pump_downloads();
        }
    }

    fn ui_reader(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let Some(rd) = self.reader.as_mut() else { self.screen = Screen::Manga; return };
        let mut back = false;
        let mut prev_ch = false;
        let mut next_ch = false;
        let mut toggle_bookmark = false;
        let title = self.manga.as_ref().map(|m| m.title.clone()).unwrap_or_default();
        let manga_id = self.manga.as_ref().map(|m| m.id);
        let (def_mode, def_rtl, def_dual) = (self.default_mode, self.default_rtl, self.default_dual);
        let ch_name = rd.chapters.get(rd.idx).map(|c| c.name.clone()).unwrap_or_default();
        let ch_id = rd.chapters.get(rd.idx).map(|c| c.id);
        let ch_bookmarked = rd.chapters.get(rd.idx).map(|c| c.bookmark).unwrap_or(false);
        let shown = compute_spread(&self.images, &rd.pages, rd.page, rd.dual && rd.mode == ReadMode::Paged);
        let before = (rd.mode, rd.rtl, rd.dual);
        let mut reset = false;
        ui.horizontal(|ui| {
            if ui.button("← Back").clicked() { back = true; }
            if ui.add_enabled(rd.idx + 1 < rd.chapters.len(), egui::Button::new("⏮")).on_hover_text("Previous chapter").clicked() { prev_ch = true; }
            if ui.add_enabled(rd.idx > 0, egui::Button::new("⏭")).on_hover_text("Next chapter").clicked() { next_ch = true; }
            ui.label(RichText::new(format!("{title} — {ch_name}")).strong());
            if !rd.pages.is_empty() {
                ui.label(match shown.1 {
                    Some(b) => format!("{}-{}/{}", shown.0 + 1, b + 1, rd.pages.len()),
                    None => format!("{}/{}", shown.0 + 1, rd.pages.len()),
                });
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(if ch_bookmarked { "🔖 Bookmarked" } else { "🏷 Bookmark" })
                    .on_hover_text("Bookmark this chapter (B)")
                    .clicked() {
                    toggle_bookmark = true;
                }
                if rd.custom && ui.small_button("Reset").on_hover_text("Go back to the default reader settings for this series").clicked() {
                    reset = true;
                }
                if rd.mode == ReadMode::Paged {
                    ui.checkbox(&mut rd.rtl, "Right-to-left");
                    ui.checkbox(&mut rd.dual, "Two pages");
                }
                egui::ComboBox::from_id_source("rm").selected_text(if rd.mode == ReadMode::Paged { "Paged" } else { "Webtoon" }).show_ui(ui, |ui| {
                    ui.selectable_value(&mut rd.mode, ReadMode::Paged, "Paged");
                    ui.selectable_value(&mut rd.mode, ReadMode::Webtoon, "Webtoon");
                });
            });
        });
        if reset {
            rd.mode = def_mode;
            rd.rtl = def_rtl;
            rd.dual = def_dual;
            rd.custom = false;
            rd.scroll_to = Some(rd.page);
            if let Some(id) = manga_id { self.db.clear_manga_reader(id); }
        } else if before != (rd.mode, rd.rtl, rd.dual) {
            // Reader settings are remembered per series.
            rd.custom = true;
            if before.0 != rd.mode { rd.scroll_to = Some(rd.page); }
            if rd.dual && !before.2 && rd.pages.len() >= 2 { rd.page = rd.page.min(rd.pages.len() - 2); }
            if let Some(id) = manga_id {
                self.db.set_manga_reader(id, if rd.mode == ReadMode::Webtoon { "webtoon" } else { "paged" }, rd.rtl, rd.dual);
            }
        }
        ui.separator();
        if rd.loading { ui.centered_and_justified(|ui| ui.spinner()); }
        if let Some(e) = &rd.error { ui.colored_label(Color32::LIGHT_RED, format!("Error: {e}")); }

        let n = rd.pages.len();
        let pages = rd.pages.clone();
        let (mode, rtl, dual, cur) = (rd.mode, rd.rtl, rd.dual, rd.page);
        let mut new_page = cur;
        let mut lv = cur; // last page currently visible
        let mut want: Vec<String> = vec![];
        let mut scroll_to = rd.scroll_to.take();
        let avail = ui.available_size();
        let mut chapter_step: i32 = 0;

        if n > 0 {
            match mode {
                ReadMode::Paged => {
                    // `cur` is the first page in reading order; with two pages the next one sits beside it.
                    let (first, second) = compute_spread(&self.images, &pages, cur, dual);
                    for k in 0..6 { if cur + k < n { want.push(pages[cur + k].clone()); } }
                    for k in 1..=2 { if cur >= k { want.push(pages[cur - k].clone()); } }
                    let (rect, resp) = ui.allocate_exact_size(avail, Sense::click());
                    match second {
                        None => draw_page(ui, &self.images, rect, &pages[first], 0.5),
                        Some(sec) => {
                            let half = rect.width() / 2.0;
                            let left_rect = Rect::from_min_size(rect.min, vec2(half, rect.height()));
                            let right_rect = Rect::from_min_size(rect.min + vec2(half, 0.0), vec2(half, rect.height()));
                            // RTL: first page on the right, next page on the left. LTR: the opposite.
                            let (lp, rp) = if rtl { (sec, first) } else { (first, sec) };
                            draw_page(ui, &self.images, left_rect, &pages[lp], 1.0);
                            draw_page(ui, &self.images, right_rect, &pages[rp], 0.0);
                        }
                    }
                    let view_last = second.unwrap_or(first);
                    let mut step: i32 = 0;
                    if resp.clicked() {
                        if let Some(p) = resp.interact_pointer_pos() {
                            let left = p.x < rect.left() + rect.width() / 3.0;
                            let right = p.x > rect.right() - rect.width() / 3.0;
                            if left { step = if rtl { 1 } else { -1 }; } else if right { step = if rtl { -1 } else { 1 }; }
                        }
                    }
                    ctx.input(|i| {
                        let (l, r) = if rtl { (1, -1) } else { (-1, 1) };
                        if i.key_pressed(Key::ArrowLeft) { step = l; }
                        if i.key_pressed(Key::ArrowRight) { step = r; }
                        if i.key_pressed(Key::Space) || i.key_pressed(Key::PageDown) || i.key_pressed(Key::ArrowDown) { step = 1; }
                        if i.key_pressed(Key::PageUp) || i.key_pressed(Key::ArrowUp) { step = -1; }
                    });
                    // Always move by exactly one page.
                    if step > 0 {
                        if view_last + 1 < n { new_page = cur + 1; } else { chapter_step = 1; }
                    } else if step < 0 {
                        if cur > 0 { new_page = cur - 1; } else { chapter_step = -1; }
                    }
                    lv = compute_spread(&self.images, &pages, new_page, dual).1.unwrap_or(new_page);
                }
                ReadMode::Webtoon => {
                    let w = avail.x.min(820.0);
                    let mut first_visible = None;
                    let mut sa = egui::ScrollArea::vertical().auto_shrink([false, false]);
                    if let Some(p) = scroll_to.take() {
                        // approximate: use stored heights through offset accumulation
                        let off: f32 = pages.iter().take(p).map(|u| match self.images.get(u) {
                            Some((Img::Ready(t), _)) => t.size_vec2().y * (w / t.size_vec2().x),
                            _ => 900.0,
                        }).sum();
                        sa = sa.vertical_scroll_offset(off);
                    }
                    sa.show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            for (i, url) in pages.iter().enumerate() {
                                let t = match self.images.get(url) { Some((Img::Ready(t), _)) => Some(t.clone()), _ => None };
                                let h = t.as_ref().map(|t| t.size_vec2().y * (w / t.size_vec2().x)).unwrap_or(900.0);
                                let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
                                if ui.is_rect_visible(rect) {
                                    want.push(url.clone());
                                    if first_visible.is_none() { first_visible = Some(i); }
                                    if let Some(t) = t {
                                        ui.painter().image(t.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                                    } else {
                                        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "Loading…", egui::FontId::proportional(16.0), Color32::GRAY);
                                    }
                                }
                            }
                            ui.add_space(20.0);
                            if ui.button("Next chapter ▶").clicked() { chapter_step = 1; }
                            ui.add_space(40.0);
                        });
                    });
                    if let Some(f) = first_visible { new_page = f; }
                    // preload a few pages past the last visible one
                    if let Some(last) = want.last().and_then(|u| pages.iter().position(|p| p == u)) {
                        for k in 1..=3 { if last + k < n { want.push(pages[last + k].clone()); } }
                    }
                    // webtoon: mark finished when the last page is visible
                    if want.iter().any(|u| *u == pages[n - 1]) { new_page = n - 1; }
                    lv = new_page;
                }
            }
        }

        // apply: bookmark toggle (toolbar button or B key), then page/chapter state below
        if toggle_bookmark || ctx.input(|i| i.key_pressed(Key::B)) {
            if let Some(id) = ch_id {
                let now = !ch_bookmarked;
                self.db.set_bookmark(id, now);
                if let Some(ch) = self.reader.as_mut().and_then(|r| r.chapters.get_mut(r.idx)) { ch.bookmark = now; }
                if let Some(ch) = self.mchapters.iter_mut().find(|c| c.id == id) { ch.bookmark = now; }
                self.toast = if now { "Chapter bookmarked 🔖".into() } else { "Bookmark removed".into() };
            }
        }
        let rd = self.reader.as_mut().unwrap();
        let changed = new_page != rd.page || lv != rd.last_visible;
        if new_page != rd.page { ctx.request_repaint(); }
        rd.page = new_page;
        rd.last_visible = lv;
        for u in want { self.request_image(&u, false); }
        if changed { self.save_progress(); }
        let idx = self.reader.as_ref().unwrap().idx;
        if back || ctx.input(|i| i.key_pressed(Key::Escape)) { self.save_progress(); self.close_reader(); return; }
        if prev_ch || chapter_step < 0 { if idx + 1 < self.reader.as_ref().unwrap().chapters.len() { self.goto_chapter(idx + 1, chapter_step < 0); } }
        else if next_ch || chapter_step > 0 {
            self.save_progress();
            if idx > 0 { self.goto_chapter(idx - 1, false); } else if chapter_step > 0 { self.toast = "No more chapters".into(); }
        }
        // goto_chapter(.., last_page=true) sets start_page=MAX -> clamped in Msg::Pages
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        ui.heading("Settings");
        ui.separator();
        ui.label(RichText::new("Sidebar").strong());
        ui.label("Choose which entries the sidebar shows and in which order. Settings always stays (so this page can always be reached again).");
        // Deferred until after the loop: applying change #1 while iterating would
        // invalidate the indices still to come, and the sidebar would jump mid-frame.
        let mut move_by: Option<(usize, isize)> = None;
        let mut toggle: Option<(Tab, bool)> = None; // tab, new "shown" value from its checkbox
        let mut reset_nav = false;
        let order = self.nav_order.clone();
        for (i, t) in order.iter().copied().enumerate() {
            ui.horizontal(|ui| {
                if ui.add_enabled(i > 0, egui::Button::new("↑")).on_hover_text("Move up").clicked() {
                    move_by = Some((i, -1));
                }
                if ui.add_enabled(i + 1 < order.len(), egui::Button::new("↓")).on_hover_text("Move down").clicked() {
                    move_by = Some((i, 1));
                }
                if t.hideable() {
                    let mut shown = !self.nav_hidden.contains(&t);
                    if ui.checkbox(&mut shown, t.label()).changed() {
                        toggle = Some((t, shown));
                    }
                } else {
                    let mut always_shown = true;
                    ui.add_enabled(false, egui::Checkbox::new(&mut always_shown, t.label()))
                        .on_hover_text("Settings cannot be hidden");
                }
            });
        }
        if ui.small_button("Reset sidebar").on_hover_text("Show every entry in the default order").clicked() {
            reset_nav = true;
        }
        if let Some((i, delta)) = move_by {
            let j = (i as isize + delta).clamp(0, order.len() as isize - 1) as usize;
            if i != j {
                self.nav_order.swap(i, j);
                self.save_nav_settings();
            }
        }
        if let Some((t, shown)) = toggle {
            if shown {
                self.nav_hidden.remove(&t);
            } else {
                self.nav_hidden.insert(t);
            }
        }
        if toggle.is_some() || reset_nav {
            if reset_nav {
                self.nav_order = Tab::ALL.to_vec();
                self.nav_hidden.clear();
            }
            self.save_nav_settings();
        }
        ui.add_space(12.0);
        ui.label(RichText::new("Extension server").strong());
        ui.label("Tachiyomi extensions are Android apps. This app runs them through Suwayomi-Server, which it can download and run for you in the background (hidden, reachable only from this computer).");
        let mut manage = self.manage_server;
        ui.horizontal(|ui| {
            ui.radio_value(&mut manage, true, "Built-in (managed by this app)");
            ui.radio_value(&mut manage, false, "My own Suwayomi server");
        });
        if manage != self.manage_server {
            self.manage_server = manage;
            self.db.set_setting("manage_server", if manage { "1" } else { "0" });
            if manage { if self.srv.installed() { self.srv.start(); } } else { self.srv.stop(); }
            self.exts.clear();
            self.stores.clear();
            self.load_sources();
            self.load_stores();
        }
        if self.manage_server {
            let st = self.srv.status();
            let (text, color) = match &st {
                SrvStatus::NotInstalled => ("Not installed".to_string(), Color32::GRAY),
                SrvStatus::Installing { msg, .. } => (msg.clone(), Color32::YELLOW),
                SrvStatus::Stopped => ("Stopped".to_string(), Color32::GRAY),
                SrvStatus::Starting => ("Starting…".to_string(), Color32::YELLOW),
                SrvStatus::Running => ("Running".to_string(), Color32::from_rgb(90, 200, 120)),
                SrvStatus::Failed(e) => (e.clone(), Color32::LIGHT_RED),
            };
            ui.horizontal_wrapped(|ui| {
                ui.label("Status:");
                ui.colored_label(color, text);
            });
            ui.horizontal(|ui| match st {
                SrvStatus::NotInstalled | SrvStatus::Failed(_) if !self.srv.installed() => {
                    if ui.button("Download and set up (about 330 MB)").clicked() { self.srv.install(); }
                }
                SrvStatus::Stopped | SrvStatus::Failed(_) => {
                    if ui.button("Start").clicked() { self.srv.start(); }
                }
                SrvStatus::Running => {
                    if ui.button("Stop").clicked() { self.srv.stop(); }
                    if ui.button("Restart").clicked() {
                        self.srv.stop();
                        self.srv.start();
                    }
                }
                _ => {}
            });
            ui.weak(format!("Server data: {}", self.srv.data_dir().display()));
            ui.weak(format!("Log file: {}", self.srv.log_path().display()));
        } else {
            ui.horizontal(|ui| {
                ui.label("Server URL:");
                ui.add(egui::TextEdit::singleline(&mut self.server).desired_width(320.0));
                if ui.button("Save & reconnect").clicked() {
                    self.server = suwayomi::norm(&self.server);
                    self.db.set_setting("server", &self.server);
                    self.exts.clear();
                    self.load_sources();
                    self.load_stores();
                    self.toast = "Saved".into();
                }
            });
        }
        if self.server_ready() {
            ui.add_space(6.0);
            self.ui_extension_repos(ui);
        }
        ui.add_space(12.0);
        ui.label(RichText::new("Downloads").strong());
        ui.label("Layout: <folder>/<Source (LANG)>/<Series>/<Chapter>/001.jpg — the same as TachiyomiJ2K on Android, so you can sync this folder with your phone's downloads folder.");
        ui.horizontal(|ui| {
            ui.label("Folder:");
            let r = ui.add(egui::TextEdit::singleline(&mut self.dl_dir).desired_width(420.0));
            if r.lost_focus() { self.db.set_setting("dl_dir", &self.dl_dir); self.scan_downloaded(); self.import_downloaded(true); }
            if ui.button("Choose…").clicked() {
                if let Some(p) = rfd::FileDialog::new().set_directory(&self.dl_dir).pick_folder() {
                    self.dl_dir = p.to_string_lossy().to_string();
                    self.db.set_setting("dl_dir", &self.dl_dir);
                    self.scan_downloaded();
                    self.import_downloaded(true);
                }
            }
        });
        if ui.checkbox(&mut self.dl_cbz, "Save new downloads as .cbz (one file per chapter)").changed() {
            self.db.set_setting("dl_cbz", if self.dl_cbz { "1" } else { "0" });
        }
        if ui.checkbox(&mut self.auto_download, "Auto-download new chapters (for series that opt in, on the series page)").changed() {
            self.db.set_setting("auto_download", if self.auto_download { "1" } else { "0" });
        }
        ui.horizontal(|ui| {
            ui.add_enabled(self.auto_download, egui::Checkbox::new(&mut self.auto_dl_unread_only, "Unread chapters only"));
            if self.auto_dl_unread_only {
                self.db.set_setting("auto_dl_unread_only", "1");
            } else {
                self.db.set_setting("auto_dl_unread_only", "0");
            }
        });
        ui.weak("Runs during Library → Update library: chapters first seen since the last update are queued. Enabling this never downloads the existing backlog.");
        ui.horizontal(|ui| {
            if ui.add_enabled(self.import_progress.is_none(), egui::Button::new("Import downloaded"))
                .on_hover_text("Scan this folder and add any series with downloaded chapters to your library, searching the same extension for unknown ones")
                .clicked() {
                self.import_downloaded(true);
            }
            self.ui_import_progress(ui);
        });
        ui.add_space(12.0);
        ui.label(RichText::new("Trackers").strong());
        ui.label("Link a series to AniList or MyAnimeList (series page → Trackers) and reading progress syncs there automatically. Paste an access token — the app never sees your password. AniList: Settings → Developer API. MyAnimeList: Profile → Settings → API.");
        for (svc, label) in crate::trackers::services() {
            let mut tok = self.tracker_tokens.get(svc).cloned().unwrap_or_default();
            ui.horizontal(|ui| {
                ui.label(format!("{label} token:"));
                ui.add(egui::TextEdit::singleline(&mut tok).password(true).hint_text("paste token…").desired_width(380.0));
                if ui.button("Test").on_hover_text("Check who this token belongs to").clicked() {
                    let (s2, t2) = (svc.to_string(), tok.trim().to_string());
                    self.spawn(move || Msg::TrackerWhoami(s2.clone(), crate::trackers::whoami(&s2, &t2)));
                }
            });
            if tok != self.tracker_tokens.get(svc).cloned().unwrap_or_default() {
                self.tracker_tokens.insert(svc.to_string(), tok.clone());
                self.db.set_tracker_token(svc, &tok);
            }
        }
        ui.add_space(12.0);
        ui.label(RichText::new("Backup").strong());
        ui.label("Export your whole library (series, chapters, read progress, categories, settings, tracker links and covers) to one .zip file, or restore one. Downloaded chapter files are not included — sync the downloads folder separately. Restoring never downgrades read progress, and existing series are matched rather than duplicated. Backup files contain tracker tokens: keep them private.");
        ui.horizontal(|ui| {
            if ui.button("Export backup…").clicked() {
                if let Some(p) = rfd::FileDialog::new().set_file_name("tachipi-backup.zip").add_filter("TachiPi backup", &["zip"]).save_file() {
                    self.spawn(move || Msg::BackupDone("export".into(), crate::backup::export_backup(&p).map(|_| format!("Backup written to {}", p.display()))));
                }
            }
            if ui.button("Restore backup…").clicked() {
                if let Some(p) = rfd::FileDialog::new().add_filter("TachiPi backup", &["zip"]).pick_file() {
                    self.spawn(move || Msg::BackupDone("restore".into(), crate::backup::restore_backup(&p)));
                }
            }
        });
        ui.add_space(12.0);
        ui.label(RichText::new("Hidden section").strong());
        ui.label("Series hidden with 🙈 Hide move to the locked Hidden tab and vanish from the Library, History and Browse — nothing on disk changes. The section locks again whenever the app closes.");
        if self.db.has_hidden_pin() {
            ui.label("A PIN is set. Change it, or remove it (removing unhides nothing by itself; hidden series stay hidden but the section can then be opened without a PIN until you set a new one).");
            ui.horizontal(|ui| {
                ui.label("Current:");
                ui.add(egui::TextEdit::singleline(&mut self.hidden_pin_current).password(true).desired_width(180.0));
            });
            ui.horizontal(|ui| {
                ui.label("New:");
                ui.add(egui::TextEdit::singleline(&mut self.hidden_pin_new).password(true).desired_width(180.0));
                ui.label("Again:");
                ui.add(egui::TextEdit::singleline(&mut self.hidden_pin_confirm).password(true).desired_width(180.0));
            });
            if ui.button("Change PIN").clicked() {
                if !self.db.verify_hidden_pin(self.hidden_pin_current.trim()) {
                    self.hidden_pin_msg = "Current PIN is wrong.".into();
                } else if self.hidden_pin_new.trim().is_empty() {
                    self.hidden_pin_msg = "New PIN must not be empty.".into();
                } else if self.hidden_pin_new != self.hidden_pin_confirm {
                    self.hidden_pin_msg = "New PINs don't match.".into();
                } else {
                    self.db.set_hidden_pin(self.hidden_pin_new.trim());
                    self.hidden_pin_current.clear();
                    self.hidden_pin_new.clear();
                    self.hidden_pin_confirm.clear();
                    self.hidden_pin_msg = "PIN changed.".into();
                }
            }
            if ui.small_button("Remove PIN").on_hover_text("Requires the current PIN above").clicked() {
                if self.db.verify_hidden_pin(self.hidden_pin_current.trim()) {
                    self.db.clear_hidden_pin();
                    self.lock_hidden();
                    self.hidden_pin_current.clear();
                    self.hidden_pin_msg = "PIN removed — the Hidden section is now open until you set a new PIN.".into();
                } else {
                    self.hidden_pin_msg = "Current PIN is wrong.".into();
                }
            }
        } else {
            ui.label("No PIN set yet. Open the Hidden tab to choose one.");
            ui.horizontal(|ui| {
                if ui.button("Open Hidden tab").clicked() {
                    self.screen = Screen::Main;
                    self.tab = Tab::Hidden;
                }
            });
        }
        if !self.hidden_pin_msg.is_empty() {
            ui.label(&self.hidden_pin_msg);
        }
        ui.add_space(12.0);
        ui.label(RichText::new("Cover cache").strong());
        ui.label(format!("Covers are saved on this computer so they still show without internet. Size: {:.1} MB", covers::size() as f64 / 1_048_576.0));
        ui.horizontal(|ui| {
            if ui.button("Clear cover cache").on_hover_text("Covers are downloaded again the next time you are online").clicked() {
                covers::clear();
                self.images.retain(|_, v| !v.1);
            }
            ui.weak(covers::dir().display().to_string());
        });
        ui.add_space(12.0);
        ui.label(RichText::new("About").strong());
        ui.horizontal(|ui| {
            ui.label(format!("TachiPi {}", crate::updates::current_version()));
            if ui.add_enabled(!self.update_checking, egui::Button::new(if self.update_checking { "Checking…" } else { "Check for updates" }))
                .on_hover_text("Asks GitHub for the newest release")
                .clicked() {
                self.update_checking = true;
                self.spawn(move || {
                    let r = crate::updates::fetch_latest().map(|rel| {
                        if crate::updates::is_newer(&rel.tag, crate::updates::current_version()) { Some(rel) } else { None }
                    });
                    Msg::UpdateChecked(r)
                });
            }
            if ui.link("Releases page").clicked() {
                let _ = open_url(crate::updates::RELEASES_URL);
            }
        });
        if let Some(rel) = &self.update_info {
            ui.colored_label(Color32::from_rgb(90, 200, 120), format!("TachiPi {} is available! You have {}.", rel.version, crate::updates::current_version()));
            ui.label(format!("Released {}", &rel.published_at[..rel.published_at.len().min(10)]));
            if ui.button("Open the release page").clicked() {
                let _ = open_url(&rel.url.clone());
            }
            if let Some(asset) = &rel.asset_url {
                ui.weak(format!("Download: {asset}"));
            }
            if !rel.body.trim().is_empty() {
                egui::ScrollArea::vertical().id_source("relnotes").max_height(140.0).show(ui, |ui| ui.label(rel.body.trim()));
            }
        }
        ui.add_space(12.0);
        ui.label(RichText::new("Appearance & updates").strong());
        let t0 = self.theme;
        ui.horizontal(|ui| {
            ui.label("Theme:");
            ui.selectable_value(&mut self.theme, ThemePref::System, "System");
            ui.selectable_value(&mut self.theme, ThemePref::Dark, "Dark");
            ui.selectable_value(&mut self.theme, ThemePref::Light, "Light");
        });
        if t0 != self.theme {
            let v = match self.theme { ThemePref::Dark => "dark", ThemePref::Light => "light", ThemePref::System => "system" };
            self.db.set_setting("theme", v);
            crate::apply_theme(&self.ctx, v);
        }
        let s0 = self.schedule_hours;
        ui.horizontal(|ui| {
            ui.label("Auto-update library every:");
            for h in [0i64, 1, 6, 12, 24] {
                let label = if h == 0 { "Off".to_string() } else { format!("{h}h") };
                if ui.selectable_label(self.schedule_hours == h, label).clicked() { self.schedule_hours = h; }
            }
        });
        if s0 != self.schedule_hours {
            self.db.set_setting("schedule_hours", &self.schedule_hours.to_string());
            if self.schedule_hours > 0 && self.last_auto_update == 0 {
                self.last_auto_update = crate::db::now();
                self.db.set_setting("last_auto_update", &self.last_auto_update.to_string());
            }
        }
        ui.weak("Runs 'Update library' automatically while the app is open (new chapters + auto-downloads). The first run is one interval after enabling.");
        let c0 = self.check_updates_on_start;
        if ui.checkbox(&mut self.check_updates_on_start, "Check for app updates on startup (daily, GitHub)").changed() {
            self.db.set_setting("check_updates_on_start", if self.check_updates_on_start { "1" } else { "0" });
            let _ = c0;
        }
        ui.add_space(12.0);
        ui.label(RichText::new("Reader defaults").strong());
        ui.weak("Changing the reader mode inside a series is remembered for that series only.");
        let (m0, r0, d0) = (self.default_mode, self.default_rtl, self.default_dual);
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.default_mode, ReadMode::Paged, "Paged");
            ui.selectable_value(&mut self.default_mode, ReadMode::Webtoon, "Webtoon");
            ui.checkbox(&mut self.default_rtl, "Right-to-left (paged)");
            ui.checkbox(&mut self.default_dual, "Two pages at a time (paged)");
        });
        if m0 != self.default_mode || r0 != self.default_rtl || d0 != self.default_dual {
            self.db.set_setting("dual", if self.default_dual { "1" } else { "0" });
            self.db.set_setting("mode", if self.default_mode == ReadMode::Webtoon { "webtoon" } else { "paged" });
            self.db.set_setting("rtl", if self.default_rtl { "1" } else { "0" });
        }
    }
}

impl eframe::App for App {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.lock_hidden(); // closing the app locks the Hidden section again
        self.srv.stop(); // only stops a server this app started
    }

    fn update(&mut self, ctx: &egui::Context, _f: &mut eframe::Frame) {
        self.poll();
        self.srv.check();
        let st = self.srv.status();
        if self.manage_server {
            if matches!(self.last_srv, SrvStatus::Installing { .. }) && st == SrvStatus::Stopped {
                self.srv.start(); // finished installing: start straight away
            }
            let running = st == SrvStatus::Running;
            if running && self.last_srv != SrvStatus::Running { self.on_server_up(); }
            if !running && self.last_srv == SrvStatus::Running { self.load_sources(); }
            if matches!(st, SrvStatus::Installing { .. } | SrvStatus::Starting) {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            }
        }
        self.last_srv = st;
        if self.dl_running { ctx.request_repaint_after(std::time::Duration::from_millis(300)); }
        if self.screen == Screen::Main {
            egui::SidePanel::left("nav").exact_width(120.0).show(ctx, |ui| {
                ui.add_space(8.0);
                // Shown in the order/visibility chosen in Settings; Settings is always present.
                let tabs = visible_tabs(&self.nav_order, &self.nav_hidden);
                for t in tabs {
                    let label = t.label().to_string();
                    if ui.selectable_label(self.tab == t, RichText::new(label).size(15.0)).clicked() {
                        self.tab = t;
                        if t == Tab::Library || t == Tab::History { self.refresh_lib(); }
                        if t == Tab::Hidden && self.hidden_unlocked { self.refresh_hidden(); }
                    }
                    ui.add_space(4.0);
                }
            });
        }
        if !self.toast.is_empty() {
            egui::TopBottomPanel::bottom("toast").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(&self.toast);
                    if let Some((id, deleted)) = self.undo_remove {
                        if ui.button("↩ Undo").on_hover_text("Restore the library entry").clicked() {
                            self.db.set_favorite(id, true);
                            self.undo_remove = None;
                            self.toast = if deleted {
                                "Back in your library (deleted downloads stay deleted)".into()
                            } else {
                                "Restored to your library".into()
                            };
                            self.refresh_lib();
                            if self.manga.as_ref().map(|m| m.id) == Some(id) {
                                self.manga = self.db.manga(id);
                            }
                        }
                    }
                    if ui.small_button("✕").clicked() {
                        self.toast.clear();
                        self.undo_remove = None;
                    }
                });
            });
        }
        if self.show_cats {
            self.ui_categories(ctx);
        }
        if self.tracker_open {
            self.ui_tracker_link(ctx);
        }
        if self.migrate_open {
            self.ui_migrate(ctx);
        }
        if self.meta_search.is_some() {
            self.ui_meta_search(ctx);
        }
        if self.global_search_open {
            self.ui_global_search(ctx);
        }
        // Scheduled library updates + optional startup update-check (desktop
        // equivalents of J2K's "schedule updating your library").
        {
            let now_s = crate::db::now();
            if self.schedule_hours > 0 && self.updating == 0 && now_s - self.last_auto_update >= self.schedule_hours * 3600 {
                self.last_auto_update = now_s;
                self.db.set_setting("last_auto_update", &now_s.to_string());
                self.update_library();
            }
            if self.check_updates_on_start && !self.update_checking && self.update_info.is_none() && now_s - self.last_update_check >= 86400 {
                self.last_update_check = now_s;
                self.db.set_setting("last_update_check", &now_s.to_string());
                self.update_checking = true;
                self.spawn(move || {
                    let r = crate::updates::fetch_latest().map(|rel| if crate::updates::is_newer(&rel.tag, crate::updates::current_version()) { Some(rel) } else { None });
                    Msg::UpdateChecked(r)
                });
            }
        }
        egui::CentralPanel::default().show(ctx, |ui| match self.screen {
            Screen::Main => match self.tab {
                Tab::Library => self.ui_library(ui),
                Tab::History => self.ui_history(ui),
                Tab::Browse => self.ui_browse(ui),
                Tab::Downloads => self.ui_downloads(ui),
                Tab::Hidden => self.ui_hidden(ui),
                Tab::Recents => self.ui_recents(ui),
                Tab::Stats => self.ui_stats(ui),
                Tab::Settings => self.ui_settings(ui),
            },
            Screen::Manga => self.ui_manga(ui),
            Screen::Reader => self.ui_reader(ctx, ui),
        });
            }
}

/// Re-fetches a series' details and re-downloads its cover into the cache (keeps the old cover if the
/// download fails, e.g. offline). If the stored key no longer resolves (Suwayomi deleted the
/// uncached row), the series is re-resolved by exact-title search so it gets a live key/cover.
fn refresh_meta(src: &dyn Source, key: &str, current_cover: Option<String>) -> Result<(MangaEntry, bool)> {
    refresh_meta_title(src, key, "", current_cover)
}

fn refresh_meta_title(src: &dyn Source, key: &str, title: &str, current_cover: Option<String>) -> Result<(MangaEntry, bool)> {
    let mut e = match src.details(key) {
        Ok(e) => e,
        Err(err) => {
            // dead key: try to heal it by exact-title search before giving up
            if !title.trim().is_empty() {
                if let Ok(Some(found)) = src.resolve_by_title(title) {
                    if !found.key.is_empty() && found.key != key {
                        found
                    } else {
                        return Err(err);
                    }
                } else {
                    return Err(err);
                }
            } else {
                return Err(err);
            }
        }
    };
    if e.cover.is_none() {
        e.cover = current_cover;
    }
    let mut cover_updated = false;
    if let Some(url) = e.cover.clone() {
        if let Ok(resp) = crate::source::client().get(&url).send().and_then(|r| r.error_for_status()).and_then(|r| r.bytes()) {
            if !resp.is_empty() {
                covers::write(&url, &resp);
                cover_updated = true;
            }
        }
    }
    Ok((e, cover_updated))
}

/// Ids of the chapters read before chapter `idx`. The list is newest-first, so "previous" = older = later in the list.
fn previous_ids(chapters: &[Chapter], idx: usize) -> Vec<i64> {
    chapters.iter().skip(idx + 1).map(|c| c.id).collect()
}

/// (index into `chapters`, chapter) pairs to display, optionally bookmarked only.
/// Indices are preserved so links/buttons still act on the right chapter.
fn displayed_chapters(chapters: &[Chapter], bookmarked_only: bool) -> Vec<(usize, Chapter)> {
    chapters
        .iter()
        .enumerate()
        .filter(|(_, c)| !bookmarked_only || c.bookmark)
        .map(|(i, c)| (i, c.clone()))
        .collect()
}

/// Opens a URL in the default browser (best effort; failure is silent).
fn open_url(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn().map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn().map(|_| ())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(url).spawn().map(|_| ())
    }
}

/// Does a library row match a search term in its title, author, artist or genres?
/// (Author/tag clicks rely on this — a plain title-only filter would miss them.)
fn lib_matches(m: &LibManga, q_lower: &str) -> bool {
    q_lower.is_empty()
        || m.title.to_lowercase().contains(q_lower)
        || m.author.to_lowercase().contains(q_lower)
        || m.artist.to_lowercase().contains(q_lower)
        || m.genres.to_lowercase().contains(q_lower)
}

/// Splits the stored genres string ("Action, Adventure, Fantasy") into tags.
fn genre_tags(genres: &str) -> Vec<String> {
    genres.split(',').map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).collect()
}

/// People credited on a series page: author first, then artist when different.
/// Short display name for a source id ("tachidesk:12" -> the source's known name,
/// otherwise the id itself). Used to label the global-search menu entry.
fn source_display_name(sources: &[SourceInfo], db: &Db, id: &str) -> String {
    if let Some(s) = sources.iter().find(|s| s.id == id) {
        return s.name.clone();
    }
    if let Some((name, _)) = db.source_info(id) {
        return name;
    }
    if id == "mangadex" {
        return "MangaDex".to_string();
    }
    id.to_string()
}

fn credited_people(author: &str, artist: &str) -> Vec<String> {
    let mut v = vec![];
    if !author.trim().is_empty() {
        v.push(author.trim().to_string());
    }
    if !artist.trim().is_empty() && artist.trim() != author.trim() {
        v.push(artist.trim().to_string());
    }
    v
}

/// Which pages are shown together. `cur` is the first page in reading order; a second page is
/// added when two-page mode is on, one exists, and neither page is a wide double-page spread.
fn spread(n: usize, cur: usize, dual: bool, wide: impl Fn(usize) -> bool) -> (usize, Option<usize>) {
    if !dual || cur + 1 >= n || wide(cur) || wide(cur + 1) { (cur, None) } else { (cur, Some(cur + 1)) }
}

/// When two-page mode starts at the end, show the last *two* pages rather than the last one alone.
fn clamp_cur(n: usize, cur: usize, dual: bool) -> usize {
    if n == 0 { 0 } else if dual && n >= 2 { cur.min(n - 2) } else { cur.min(n - 1) }
}

fn compute_spread(images: &HashMap<String, (Img, bool)>, pages: &[String], cur: usize, dual: bool) -> (usize, Option<usize>) {
    if pages.is_empty() { return (0, None); }
    spread(pages.len(), cur.min(pages.len() - 1), dual, |i| {
        matches!(images.get(&pages[i]), Some((Img::Ready(t), _)) if t.size_vec2().x > t.size_vec2().y)
    })
}

/// Draws a page fitted inside `rect`; `align_x` 0.0 = hug left, 1.0 = hug right, 0.5 = centre.
fn draw_page(ui: &egui::Ui, images: &HashMap<String, (Img, bool)>, rect: Rect, url: &str, align_x: f32) {
    match images.get(url) {
        Some((Img::Ready(t), _)) => {
            let sz = t.size_vec2();
            let s = (rect.width() / sz.x).min(rect.height() / sz.y);
            let size = sz * s;
            let min = pos2(rect.left() + (rect.width() - size.x) * align_x, rect.center().y - size.y / 2.0);
            ui.painter().image(t.id(), Rect::from_min_size(min, size), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        Some((Img::Failed, _)) => {
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "Failed to load page", egui::FontId::proportional(18.0), Color32::LIGHT_RED);
        }
        _ => {
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "Loading…", egui::FontId::proportional(18.0), Color32::GRAY);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Listing;

    /// Simulates pressing "next" repeatedly and records what is shown, mirroring ui_reader's rules.
    fn walk(n: usize, dual: bool, rtl: bool) -> Vec<(usize, usize)> {
        let mut out = vec![];
        let mut cur = 0;
        loop {
            let (f, s) = spread(n, cur, dual, |_| false);
            let (l, r) = if rtl { (s.unwrap_or(f), f) } else { (f, s.unwrap_or(f)) };
            out.push((l, r));
            if s.unwrap_or(f) + 1 < n { cur += 1 } else { break }
        }
        out
    }

    struct OneCover(String);
    impl Source for OneCover {
        fn name(&self) -> String { "x".into() }
        fn popular(&self, _: u32) -> Result<Listing> { unimplemented!() }
        fn latest(&self, _: u32) -> Result<Listing> { unimplemented!() }
        fn search(&self, _: &str, _: u32) -> Result<Listing> { unimplemented!() }
        fn details(&self, _: &str) -> Result<MangaEntry> {
            Ok(MangaEntry { title: "T".into(), cover: Some(self.0.clone()), ..Default::default() })
        }
        fn resolve_by_title(&self, _: &str) -> anyhow::Result<Option<MangaEntry>> { Ok(None) }
        fn chapters(&self, _: &str) -> Result<Vec<ChapterEntry>> { unimplemented!() }
        fn pages(&self, _: &str, _: &str) -> Result<Vec<String>> { unimplemented!() }
    }

    #[test]
    fn refreshed_cover_stays_available_offline() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/cover.png", l.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            // serve exactly one request, then the "network" is gone
            if let Ok((mut s, _)) = l.accept() {
                let mut b = [0u8; 1024];
                let _ = s.read(&mut b);
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nCOVER");
            }
        });
        covers::remove(&url);
        let (e, updated) = refresh_meta(&OneCover(url.clone()), "k", None).unwrap();
        handle.join().unwrap();
        assert!(updated && e.cover.as_deref() == Some(url.as_str()));
        assert_eq!(covers::read(&url).unwrap(), b"COVER");
        // offline refresh: details still work (source is mocked) but the download fails -> old cover is kept
        let (_, updated) = refresh_meta(&OneCover(url.clone()), "k", None).unwrap();
        assert!(!updated);
        assert_eq!(covers::read(&url).unwrap(), b"COVER");
        covers::remove(&url);
    }

    /// A series whose stored key died (Suwayomi deleted the uncached row) must be
    /// re-resolved by exact-title search during a metadata refresh.
    struct DeadKey;
    impl Source for DeadKey {
        fn name(&self) -> String { "x".into() }
        fn popular(&self, _: u32) -> Result<Listing> { unimplemented!() }
        fn latest(&self, _: u32) -> Result<Listing> { unimplemented!() }
        fn search(&self, _: &str, _: u32) -> Result<Listing> { unimplemented!() }
        fn details(&self, _: &str) -> Result<MangaEntry> { Err(anyhow::anyhow!("Collection is empty")) }
        fn resolve_by_title(&self, title: &str) -> anyhow::Result<Option<MangaEntry>> {
            Ok(Some(MangaEntry { key: "65".into(), title: title.into(), cover: Some("http://127.0.0.1:4567/api/v1/manga/65/thumbnail".into()), ..Default::default() }))
        }
        fn chapters(&self, _: &str) -> Result<Vec<ChapterEntry>> { unimplemented!() }
        fn pages(&self, _: &str, _: &str) -> Result<Vec<String>> { unimplemented!() }
    }

    #[test]
    fn refresh_meta_heals_a_dead_key_by_title() {
        let (e, _) = refresh_meta_title(&DeadKey, "34", "Mushoku Tensei - Jobless Reincarnation", Some("http://127.0.0.1:4567/api/v1/manga/34/thumbnail".into())).unwrap();
        assert_eq!(e.key, "65"); // healed to the live key…
        assert_eq!(e.cover.as_deref(), Some("http://127.0.0.1:4567/api/v1/manga/65/thumbnail")); // …and its cover
    }

    #[test]
    fn previous_means_older_chapters() {
        let mk = |id| Chapter { id, key: id.to_string(), name: format!("c{id}"), scanlator: String::new(), date: 0, read: false, last_page: 0, bookmark: false };
        let list = vec![mk(4), mk(3), mk(2), mk(1)]; // newest first
        assert_eq!(previous_ids(&list, 1), vec![2, 1]); // before chapter 3: chapters 2 and 1
        assert!(previous_ids(&list, 3).is_empty());
        assert_eq!(previous_ids(&list, 0), vec![3, 2, 1]);
    }

    #[test]
    fn rtl_page_two_moves_to_the_right_one_page_at_a_time() {
        // (left, right): 1 right/2 left, then 2 right/3 left, ...
        assert_eq!(walk(4, true, true), vec![(1, 0), (2, 1), (3, 2)]);
    }

    #[test]
    fn ltr_is_the_mirror_image() {
        assert_eq!(walk(4, true, false), vec![(0, 1), (1, 2), (2, 3)]);
    }

    #[test]
    fn single_page_mode_unchanged() {
        assert_eq!(walk(3, false, false), vec![(0, 0), (1, 1), (2, 2)]);
    }

    #[test]
    fn wide_spreads_stand_alone() {
        let wide = |i: usize| i == 2;
        assert_eq!(spread(6, 1, true, wide), (1, None)); // page 2 is wide -> page 1 alone
        assert_eq!(spread(6, 2, true, wide), (2, None)); // the spread itself is alone
        assert_eq!(spread(6, 3, true, wide), (3, Some(4)));
    }

    #[test]
    fn nav_defaults_when_unset() {
        let (order, hidden) = parse_nav_order(None, None);
        assert_eq!(order, Tab::ALL.to_vec());
        assert!(hidden.is_empty());
        assert_eq!(visible_tabs(&order, &hidden), Tab::ALL.to_vec());
        assert_eq!(first_visible_tab(&order, &hidden), Tab::Library);
    }

    #[test]
    fn nav_parsing_tolerates_junk_and_never_hides_settings() {
        // unknown keys, duplicates, blanks and a missing tab (downloads -> appended)
        let (order, hidden) = parse_nav_order(
            Some("browse, library ,browse,,bogus,settings"),
            Some("settings,downloads,history,bogus, downloads"),
        );
        assert_eq!(order, vec![Tab::Browse, Tab::Library, Tab::Settings, Tab::Recents, Tab::History, Tab::Downloads, Tab::Stats, Tab::Hidden]);
        assert_eq!(hidden, HashSet::from([Tab::Downloads, Tab::History]));
        assert!(!hidden.contains(&Tab::Settings));
        assert!(!hidden.contains(&Tab::Hidden)); // Hidden can never be sidebar-hidden either
        assert_eq!(visible_tabs(&order, &hidden), vec![Tab::Browse, Tab::Library, Tab::Settings, Tab::Recents, Tab::Stats, Tab::Hidden]);
        // encoding round-trips
        assert_eq!(parse_nav_order(Some(&encode_nav_order(&order)), Some(&encode_nav_hidden(&hidden))), (order.clone(), hidden.clone()));
    }

    #[test]
    fn nav_fallback_is_a_visible_tab() {
        // everything hideable hidden: only Settings and Hidden remain (both un-hideable)
        let hidden: HashSet<Tab> = Tab::ALL.iter().copied().filter(|t| t.hideable()).collect();
        assert_eq!(visible_tabs(&Tab::ALL, &hidden), vec![Tab::Hidden, Tab::Settings]);
        assert_eq!(first_visible_tab(&Tab::ALL, &hidden), Tab::Hidden);
        // first tab hidden at startup -> start on the next visible one
        let hidden2: HashSet<Tab> = HashSet::from([Tab::Library]);
        assert_eq!(first_visible_tab(&Tab::ALL, &hidden2), Tab::Recents);
    }

    #[test]
    fn bookmarked_only_filter_preserves_indices() {
        let mk = |id: i64, bookmark: bool| Chapter { id, key: id.to_string(), name: format!("c{id}"), scanlator: String::new(), date: 0, read: false, last_page: 0, bookmark };
        let chs = vec![mk(1, false), mk(2, true), mk(3, false), mk(4, true)];
        assert_eq!(displayed_chapters(&chs, false).iter().map(|(i, c)| (*i, c.id)).collect::<Vec<_>>(), vec![(0, 1), (1, 2), (2, 3), (3, 4)]);
        assert_eq!(displayed_chapters(&chs, true).iter().map(|(i, c)| (*i, c.id)).collect::<Vec<_>>(), vec![(1, 2), (3, 4)]);
    }

    #[test]
    fn j2k_sort_criteria_and_directions() {
        fn m(id: i64, title: &str, unread: i64, total: i64, last_read: i64, added: i64, latest: i64, fetched: i64) -> LibManga {
            LibManga { id, title: title.into(), cover: None, author: String::new(), artist: String::new(), genres: String::new(), unread, total, last_read, added, latest_chapter: latest, date_fetched: fetched, lib_order: 0 }
        }
        let mut v = vec![
            m(1, "Beta", 0, 10, 100, 50, 500, 900),
            m(2, "Alpha", 3, 2, 300, 10, 900, 300),
            m(3, "Gamma", 1, 30, 200, 100, 100, 600),
        ];
        let ids = |v: &[LibManga]| v.iter().map(|x| x.id).collect::<Vec<_>>();
        sort_library(&mut v, Sort::Title, true);
        assert_eq!(ids(&v), vec![2, 1, 3]);
        sort_library(&mut v, Sort::Title, false);
        assert_eq!(ids(&v), vec![3, 1, 2]);
        sort_library(&mut v, Sort::LastRead, false);
        assert_eq!(ids(&v), vec![2, 3, 1]);
        sort_library(&mut v, Sort::LatestChapter, false);
        assert_eq!(ids(&v), vec![2, 1, 3]);
        sort_library(&mut v, Sort::TotalChapters, true);
        assert_eq!(ids(&v), vec![2, 1, 3]);
        sort_library(&mut v, Sort::Added, false);
        assert_eq!(ids(&v), vec![3, 1, 2]);
        sort_library(&mut v, Sort::DateFetched, false);
        assert_eq!(ids(&v), vec![1, 3, 2]);
        sort_library(&mut v, Sort::Unread, true);
        assert_eq!(ids(&v), vec![3, 2, 1]); // fewest unread first, zero-unread last (J2K)
        sort_library(&mut v, Sort::Unread, false);
        // Descending: most unread first, zero-unread still pinned last (J2K).
        assert_eq!(ids(&v), vec![2, 3, 1]);
        assert_eq!(Sort::from_key("last_manga_update"), Some(Sort::LatestChapter));
        assert_eq!(Sort::from_key("chapter_fetch_date"), Some(Sort::DateFetched));
        assert_eq!(Sort::from_key("drag_and_drop"), Some(Sort::DragAndDrop));
        assert!(!Sort::DragAndDrop.allows_direction());

        // Manual order: placed series first by position; unplaced seed after, by title.
        let mut d = vec![
            m(1, "Beta", 0, 0, 0, 0, 0, 0),
            m(2, "Alpha", 0, 0, 0, 0, 0, 0),
            m(3, "Gamma", 0, 0, 0, 0, 0, 0),
        ];
        d[0].lib_order = 2; // Beta placed second
        d[2].lib_order = 1; // Gamma placed first
        sort_library(&mut d, Sort::DragAndDrop, true);
        assert_eq!(ids(&d), vec![3, 1, 2]); // Gamma, Beta, then unplaced Alpha
        // Direction toggle is meaningless for manual order (ignored).
        sort_library(&mut d, Sort::DragAndDrop, false);
        assert_eq!(ids(&d), vec![3, 1, 2]);
        assert!(!Sort::LastRead.default_ascending());
        assert!(!Sort::LatestChapter.default_ascending());
        assert!(!Sort::Added.default_ascending());
        assert!(!Sort::DateFetched.default_ascending());
        assert!(Sort::Title.default_ascending());
    }

    #[test]
    fn library_search_matches_meta_fields() {
        let m = LibManga { id: 1, title: "One Piece".into(), cover: None, author: "Eiichiro Oda".into(), artist: String::new(), genres: "Action, Adventure".into(), unread: 0, total: 0, last_read: 0, added: 0, latest_chapter: 0, date_fetched: 0, lib_order: 0 };
        assert!(lib_matches(&m, "oda"));
        assert!(lib_matches(&m, "action"));
        assert!(lib_matches(&m, "one piece"));
        assert!(!lib_matches(&m, "naruto"));
        assert!(lib_matches(&m, ""));
    }

    #[test]
    fn meta_tags_split_and_dedupe() {
        assert_eq!(genre_tags("Action, Adventure ,Fantasy,"), vec!["Action", "Adventure", "Fantasy"]);
        assert!(genre_tags("").is_empty());
        assert!(genre_tags(" , ,").is_empty());
        assert_eq!(credited_people("Eiichiro Oda", ""), vec!["Eiichiro Oda"]);
        assert_eq!(credited_people("A", "B"), vec!["A", "B"]);
        assert_eq!(credited_people("A", "A"), vec!["A"]); // same person: shown once
        assert!(credited_people("", "").is_empty());
        assert_eq!(credited_people("  ", "  "), Vec::<String>::new());
    }

    #[test]
    fn end_of_chapter_shows_last_two_pages() {
        assert_eq!(clamp_cur(10, usize::MAX - 1, true), 8);
        assert_eq!(clamp_cur(1, 5, true), 0);
        assert_eq!(clamp_cur(10, 9, false), 9);
    }
}
