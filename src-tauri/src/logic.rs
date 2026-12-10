
//! Pure UI-independent logic ported from the old egui `app.rs`:
//! sidebar nav parsing, TachiyomiJ2K library sorting, metadata refresh with
//! dead-key healing, and reader spread helpers. No rendering code here.

// ---------- library sorting (TachiyomiJ2K) ----------

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Sort {
    Title,
    LastRead,
    LatestChapter,
    Unread,
    TotalChapters,
    Added,
    DateFetched,
    DragAndDrop,
}

impl Sort {
    pub fn key(self) -> &'static str {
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
    pub fn from_key(s: &str) -> Option<Sort> {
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
    pub fn default_ascending(self) -> bool {
        !matches!(self, Sort::LastRead | Sort::LatestChapter | Sort::Added | Sort::DateFetched)
    }
    pub fn allows_direction(self) -> bool {
        self != Sort::DragAndDrop
    }
}

/// J2K-style comparator: primary field, then alphabetical title as the stable
/// tie-breaker. Zero unread rows follow J2K's special placement relative to
/// the selected direction.
pub fn compare_lib(a: &LibManga, b: &LibManga, sort: Sort, ascending: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    // Direction model (J2K): ascending = natural field order; descending inverts it.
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

pub fn sort_library(items: &mut [LibManga], sort: Sort, ascending: bool) {
    items.sort_by(|a, b| compare_lib(a, b, sort, ascending));
}

// Pure UI-independent logic ported from the old egui `app.rs`:
// sidebar nav parsing, TachiyomiJ2K library sorting, metadata refresh with
// dead-key healing, and reader spread helpers. No rendering code here.

use crate::covers;
use crate::db::{Chapter, Db, LibManga};
use crate::source::{MangaEntry, Source};
use anyhow::Result;
use std::collections::HashSet;

pub const TABS: [&str; 8] = [
    "library", "recents", "history", "browse", "downloads", "stats", "hidden", "settings",
];

/// Tabs that may be hidden from the sidebar. Settings (the way back) and Hidden
/// (never hideable, matching the old app) always stay.
pub fn hideable(tab: &str) -> bool {
    tab != "settings" && tab != "hidden"
}

/// Parses the persisted sidebar settings into a full order (every tab exactly once)
/// and the set of hidden tabs. Unknown, duplicate or missing entries are tolerated
/// (missing tabs are appended in the default order); Settings/Hidden are never hidden.
pub fn parse_nav_order(order: Option<&str>, hidden: Option<&str>) -> (Vec<String>, HashSet<String>) {
    let mut ord: Vec<String> = vec![];
    if let Some(s) = order {
        for part in s.split(',') {
            let t = part.trim().to_string();
            if TABS.contains(&t.as_str()) && !ord.contains(&t) {
                ord.push(t);
            }
        }
    }
    for t in TABS {
        if !ord.iter().any(|x| x == t) {
            ord.push(t.to_string());
        }
    }
    let mut hid: HashSet<String> = HashSet::new();
    if let Some(s) = hidden {
        for part in s.split(',') {
            let t = part.trim().to_string();
            if TABS.contains(&t.as_str()) && hideable(&t) {
                hid.insert(t);
            }
        }
    }
    (ord, hid)
}

pub fn encode_nav_order(order: &[String]) -> String {
    order.join(",")
}

pub fn encode_nav_hidden(hidden: &HashSet<String>) -> String {
    // default order, so the stored value is stable regardless of HashSet iteration order
    TABS.iter().filter(|t| hidden.contains(**t)).map(|t| *t).collect::<Vec<_>>().join(",")
}

/// Tabs shown in the sidebar, in sidebar order.
pub fn visible_tabs(order: &[String], hidden: &HashSet<String>) -> Vec<String> {
    order.iter().filter(|t| !hidden.contains(*t)).cloned().collect()
}

/// First visible tab (Settings is always visible, so this always finds one).
pub fn first_visible_tab(order: &[String], hidden: &HashSet<String>) -> String {
    visible_tabs(order, hidden).into_iter().next().unwrap_or_else(|| "settings".to_string())
}

/// Persists the sidebar order/visibility. Returns the tab to fall back to when the
/// currently shown tab was just hidden, so the user is never stranded on a page
/// that no longer has a sidebar entry.
pub fn save_nav_settings(db: &Db, order: &[String], hidden: &HashSet<String>, current: &str) -> Option<String> {
    db.set_setting("nav_order", &encode_nav_order(order));
    db.set_setting("nav_hidden", &encode_nav_hidden(hidden));
    if hidden.contains(current) {
        Some(first_visible_tab(order, hidden))
    } else {
        None
    }
}

// ---------- metadata refresh ----------

/// Re-fetches a series' details and re-downloads its cover into the cache (keeps the old cover if the
/// download fails, e.g. offline). If the stored key no longer resolves (Suwayomi deleted the
/// uncached row), the series is re-resolved by exact-title search so it gets a live key/cover.
pub fn refresh_meta(src: &dyn Source, key: &str, current_cover: Option<String>) -> Result<(MangaEntry, bool)> {
    refresh_meta_title(src, key, "", current_cover)
}

pub fn refresh_meta_title(src: &dyn Source, key: &str, title: &str, current_cover: Option<String>) -> Result<(MangaEntry, bool)> {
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

// ---------- small helpers ----------

/// Ids of the chapters read before chapter `idx`. The list is newest-first, so "previous" = older = later in the list.
pub fn previous_ids(chapters: &[Chapter], idx: usize) -> Vec<i64> {
    chapters.iter().skip(idx + 1).map(|c| c.id).collect()
}

/// (index into `chapters`, chapter) pairs to display, optionally bookmarked only.
/// Indices are preserved so links/buttons still act on the right chapter.
pub fn displayed_chapters(chapters: &[Chapter], bookmarked_only: bool) -> Vec<(usize, Chapter)> {
    chapters
        .iter()
        .enumerate()
        .filter(|(_, c)| !bookmarked_only || c.bookmark)
        .map(|(i, c)| (i, c.clone()))
        .collect()
}

/// Does a library row match a search term in its title, author, artist or genres?
/// (Author/tag clicks rely on this — a plain title-only filter would miss them.)
pub fn lib_matches(m: &LibManga, q_lower: &str) -> bool {
    q_lower.is_empty()
        || m.title.to_lowercase().contains(q_lower)
        || m.author.to_lowercase().contains(q_lower)
        || m.artist.to_lowercase().contains(q_lower)
        || m.genres.to_lowercase().contains(q_lower)
}

/// Splits the stored genres string ("Action, Adventure, Fantasy") into tags.
pub fn genre_tags(genres: &str) -> Vec<String> {
    genres.split(',').map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).collect()
}

/// Extracts related-series titles from a description that carries a
/// "Related Series:" (and variants) section — many Tachiyomi extensions embed
/// sequel/spin-off lists there as plain text (comma/newline/bullet separated,
/// sometimes with URLs or trailing author credits the parser must drop).
/// Returns title-only entries, de-duplicated case-insensitively, capped.
pub fn related_from_description(description: &str) -> Vec<String> {
    const MARKERS: [&str; 14] = [
        // Plural "(s)" headings first, so the longest marker wins and the
        // "(s)" never leaks into the first extracted title.
        "related series(s):", "related series (s):", "related series(s)", "related series (s)",
        "related manga(s):", "related manga (s):", "related manga(s)", "related manga (s)",
        "related series:",
        "related series",
        "related manga:",
        "related manga",
        "related titles:",
        "related titles",
    ];
    // Headings/labels that end the related list when they start a line.
    const STOP_HEADS: [&str; 8] = [
        "author", "artist", "story", "art", "original", "source", "synopsis", "description",
    ];
    let lower = description.to_lowercase();
    let mut content_start: Option<usize> = None;
    for m in MARKERS {
        if let Some(pos) = lower.find(m) {
            let mut end = pos + m.len();
            // Lowercasing can change byte lengths for a few exotic chars; never
            // slice mid-char in the original string.
            while end < description.len() && !description.is_char_boundary(end) {
                end += 1;
            }
            content_start = Some(end);
            break;
        }
    }
    let Some(start) = content_start else { return vec![] };
    let rest = &description[start..];
    // Belt and braces: a "(s)" glued to the marker without a colon before it.
    let rest = match rest.strip_prefix("(s)").or_else(|| rest.strip_prefix("(S)")) {
        Some(r) => r,
        None => rest,
    };

    let clean = |seg: &str| -> Option<String> {
        // Markdown link [Title](url) -> Title
        let mut s = seg.trim().to_string();
        // A leftover "(s)"/"s):" plural marker glued to the first title must
        // never become a (searchable) entry of its own.
        if let Some(r) = s.strip_prefix("(s)").or_else(|| s.strip_prefix("(S)")) {
            s = r.trim_start_matches(|c| matches!(c, ':' | ' ')).trim().to_string();
        } else if let Some(r) = s.strip_prefix("s):") {
            s = r.trim().to_string();
        }
        if s.starts_with('[') {
            if let Some(close) = s.find("](") {
                s = s[1..close].trim().to_string();
            }
        }
        // Drop a trailing URL and the whitespace before it.
        if let Some(u) = s.find(" http") {
            s.truncate(u);
        }
        // Drop a parenthetical credit/URL tail: "Foo (Author: X)" / "Foo (https://…)".
        if let Some(open) = s.rfind('(') {
            let tail = s[open..].to_lowercase();
            if tail.contains("http") || tail.contains("author") || tail.contains("artist") {
                s.truncate(open);
            }
        }
        let s = s
            .trim()
            .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '[' | ']' | '(' | ')' | '*' | '_'))
            .trim_end_matches(|c| matches!(c, '.' | ',' | ';' | ':'))
            .trim()
            .to_string();
        let chars = s.chars().count();
        if chars < 2 || chars > 120 || s.ends_with(':') {
            return None;
        }
        if !s.chars().any(|c| c.is_alphanumeric()) {
            return None;
        }
        // Heading-like fragments ("Author:") and credit labels are not titles.
        let words = s.split_whitespace().count();
        if words > 14 {
            return None;
        }
        Some(s)
    };

    let mut out: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut push_seg = |seg: &str, out: &mut Vec<String>| {
        if let Some(t) = clean(seg) {
            if seen.insert(t.to_lowercase()) && out.len() < 20 {
                out.push(t);
            }
        }
    };

    let mut saw_any_line = false;
    for (idx, raw_line) in rest.lines().enumerate() {
        let line = raw_line.trim().trim_start_matches(|c| matches!(c, ':' | '-' | '—' | '–'));
        let line = line.trim();
        if line.is_empty() {
            // A blank line ends the section once something was listed.
            if saw_any_line || idx > 0 {
                break;
            }
            continue;
        }
        let low = line.to_lowercase();
        if STOP_HEADS.iter().any(|h| low.starts_with(h)) && (low.contains(':') || line.ends_with(':')) {
            break;
        }
        // A short "Heading:" line ends the list (but the marker's own first
        // content line is allowed through even if it is a plain title line).
        if idx > 0 && line.ends_with(':') && line.split_whitespace().count() <= 4 {
            break;
        }
        saw_any_line = true;
        // Strip a bullet / enumeration prefix, then split comma/semicolon lists.
        let stripped = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("• "))
            .or_else(|| line.strip_prefix("* "))
            .or_else(|| line.strip_prefix("– "))
            .unwrap_or(line);
        let stripped = {
            let bytes = stripped.as_bytes();
            let mut n = 0;
            while n < bytes.len() && bytes[n].is_ascii_digit() {
                n += 1;
            }
            if n > 0 && n < bytes.len() && matches!(bytes[n], b'.' | b')') {
                stripped[n + 1..].trim_start()
            } else {
                stripped
            }
        };
        for seg in stripped.split([';', ',']) {
            push_seg(seg, &mut out);
        }
        if out.len() >= 20 {
            break;
        }
    }
    out
}

/// The description as shown on the series page: the "Related Series:" section
/// is removed (when related titles exist), because the page renders those
/// titles as the clickable Related line — showing the raw text section too
/// would duplicate it. Text before the marker line, any prose before the
/// marker on its own line, and everything from the next section heading
/// onward is preserved. No marker -> the description is returned unchanged.
pub fn description_without_related(description: &str) -> String {
    const MARKERS: [&str; 14] = [
        "related series(s):", "related series (s):", "related series(s)", "related series (s)",
        "related manga(s):", "related manga (s):", "related manga(s)", "related manga (s)",
        "related series:",
        "related series",
        "related manga:",
        "related manga",
        "related titles:",
        "related titles",
    ];
    const STOP_HEADS: [&str; 8] = [
        "author", "artist", "story", "art", "original", "source", "synopsis", "description",
    ];
    let lower = description.to_lowercase();
    let mut found: Option<(usize, usize)> = None;
    for m in MARKERS {
        if let Some(pos) = lower.find(m) {
            let mut end = pos + m.len();
            while end < description.len() && !description.is_char_boundary(end) {
                end += 1;
            }
            found = Some((pos, end));
            break;
        }
    }
    let Some((marker_pos, marker_end)) = found else { return description.to_string() };
    let line_start = description[..marker_pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let same_line_before = &description[line_start..marker_pos];
    let mut scan_start = marker_end;
    if let Some(r) = description[scan_start..]
        .strip_prefix("(s)")
        .or_else(|| description[scan_start..].strip_prefix("(S)"))
    {
        scan_start = description.len() - r.len();
    }
    // Find the first line that ends the list (blank line, a credit/synopsis
    // heading, or a short "Heading:" line); the section runs until there.
    let mut list_end = description.len();
    let mut offset = scan_start;
    let mut saw_content = false;
    let mut first_segment = true;
    for seg in description[scan_start..].split_inclusive('\n') {
        let line = seg.trim();
        if line.is_empty() {
            if saw_content || !first_segment {
                // Stop at the *end* of this blank line: its newline(s) stay
                // part of the kept text, so a paragraph break still renders
                // as a paragraph break. (A single blank line is "\n".)
                list_end = offset + seg.len();
                break;
            }
        } else {
            let low = line.to_lowercase();
            let is_stop = STOP_HEADS.iter().any(|h| low.starts_with(h))
                && (low.contains(':') || line.ends_with(':'));
            let is_heading = !first_segment
                && saw_content
                && line.ends_with(':')
                && line.split_whitespace().count() <= 4;
            if is_stop || is_heading {
                list_end = offset;
                break;
            }
            saw_content = true;
        }
        first_segment = false;
        offset += seg.len();
    }
    let mut out = String::with_capacity(description.len());
    out.push_str(&description[..line_start]);
    if !same_line_before.trim().is_empty() {
        out.push_str(same_line_before);
        let after = &description[list_end..];
        if !after.is_empty() && !after.starts_with('\n') && !out.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str(&description[list_end..]);
    out.trim().to_string()
}

/// People credited on a series page: author first, then artist when different.
pub fn credited_people(author: &str, artist: &str) -> Vec<String> {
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
pub fn spread(n: usize, cur: usize, dual: bool, wide: impl Fn(usize) -> bool) -> (usize, Option<usize>) {
    if !dual || cur + 1 >= n || wide(cur) || wide(cur + 1) { (cur, None) } else { (cur, Some(cur + 1)) }
}

/// When two-page mode starts at the end, show the last *two* pages rather than the last one alone.
pub fn clamp_cur(n: usize, cur: usize, dual: bool) -> usize {
    if n == 0 { 0 } else if dual && n >= 2 { cur.min(n - 2) } else { cur.min(n - 1) }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{ChapterEntry, Listing};

    #[test]
    fn nav_defaults_when_unset() {
        let (order, hidden) = parse_nav_order(None, None);
        let expected: Vec<String> = TABS.iter().map(|s| s.to_string()).collect();
        assert_eq!(order, expected);
        assert!(hidden.is_empty());
        assert_eq!(visible_tabs(&order, &hidden), expected);
        assert_eq!(first_visible_tab(&order, &hidden), "library");
    }

    #[test]
    fn nav_parsing_tolerates_junk_and_never_hides_settings() {
        // unknown keys, duplicates, blanks and a missing tab (downloads -> appended)
        let (order, hidden) = parse_nav_order(
            Some("browse, library ,browse,,bogus,settings"),
            Some("settings,downloads,history,bogus, downloads"),
        );
        assert_eq!(order, vec!["browse", "library", "settings", "recents", "history", "downloads", "stats", "hidden"]);
        assert_eq!(hidden, HashSet::from(["downloads".to_string(), "history".to_string()]));
        assert!(!hidden.contains("settings"));
        assert!(!hidden.contains("hidden")); // Hidden can never be sidebar-hidden either
        assert_eq!(visible_tabs(&order, &hidden), vec!["browse", "library", "settings", "recents", "stats", "hidden"]);
        // encoding round-trips
        assert_eq!(parse_nav_order(Some(&encode_nav_order(&order)), Some(&encode_nav_hidden(&hidden))), (order.clone(), hidden.clone()));
    }

    #[test]
    fn nav_fallback_is_a_visible_tab() {
        // everything hideable hidden: only Settings and Hidden remain (both un-hideable)
        let hidden: HashSet<String> = TABS.iter().copied().filter(|t| hideable(t)).map(|s| s.to_string()).collect();
        let all: Vec<String> = TABS.iter().map(|s| s.to_string()).collect();
        assert_eq!(visible_tabs(&all, &hidden), vec!["hidden", "settings"]);
        assert_eq!(first_visible_tab(&all, &hidden), "hidden");
        // first tab hidden at startup -> start on the next visible one
        let hidden2: HashSet<String> = HashSet::from(["library".to_string()]);
        assert_eq!(first_visible_tab(&all, &hidden2), "recents");
    }

    #[test]
    fn bookmarked_only_filter_preserves_indices() {
        let mk = |id| Chapter { id, key: id.to_string(), name: format!("c{id}"), scanlator: String::new(), date: 0, read: false, last_page: 0, bookmark: false };
        let mut chs = vec![mk(1), mk(2), mk(3), mk(4)];
        chs[1].bookmark = true;
        chs[3].bookmark = true;
        assert_eq!(displayed_chapters(&chs, false).iter().map(|(i, c)| (*i, c.id)).collect::<Vec<_>>(), vec![(0, 1), (1, 2), (2, 3), (3, 4)]);
        assert_eq!(displayed_chapters(&chs, true).iter().map(|(i, c)| (*i, c.id)).collect::<Vec<_>>(), vec![(1, 2), (3, 4)]);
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
    fn related_series_parse_from_description() {
        // Comma list on the marker line, then author credit stops it.
        let d = "A boy travels.\nRelated Series: Solo Leveling, Solo Leveling: Ragnarok\nAuthor: Chugong";
        assert_eq!(
            related_from_description(d),
            vec!["Solo Leveling", "Solo Leveling: Ragnarok"]
        );
        // Bullet list on following lines, markdown links and a trailing URL.
        let d2 = "Sequel of X.\nRelated series:\n- [Foo Bar](https://example.com/foo) https://example.com/foo\n- Baz (https://example.com/baz)\n- Foo Bar";
        assert_eq!(related_from_description(d2), vec!["Foo Bar", "Baz"]);
        // No section at all -> nothing, and never the prose itself.
        assert!(related_from_description("A story about related matters of state.").is_empty());
        assert!(related_from_description("").is_empty());
        // "(s)" plural headings: the "(s)" must never become a title.
        assert_eq!(
            related_from_description("Related Series(s): Foo, (s) Bar"),
            vec!["Foo", "Bar"]
        );
        assert_eq!(
            related_from_description("Related series (s):\nSolo Leveling"),
            vec!["Solo Leveling"]
        );
    }

    #[test]
    fn description_related_section_can_be_removed() {
        // Marker on its own line: everything before and from the next heading
        // onward survives, the section in between is gone.
        let d = "Intro prose.\nRelated Series(s): Foo, Bar\nAuthor: Someone";
        assert_eq!(description_without_related(d), "Intro prose.\nAuthor: Someone");
        // Marker mid-prose: prose before it and the rest of the paragraph stay.
        let d2 = "A boy travels. Related series: Foo, Bar\n\nNext paragraph.";
        assert_eq!(description_without_related(d2), "A boy travels. \nNext paragraph.");
        // No section -> untouched.
        assert_eq!(description_without_related("Just prose."), "Just prose.");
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
    }

    #[test]
    fn end_of_chapter_shows_last_two_pages() {
        assert_eq!(clamp_cur(10, usize::MAX - 1, true), 8);
        assert_eq!(clamp_cur(1, 5, true), 0);
        assert_eq!(clamp_cur(10, 9, false), 9);
    }

    #[test]
    fn wide_spreads_stand_alone() {
        let wide = |i: usize| i == 2;
        assert_eq!(spread(6, 1, true, wide), (1, None)); // page 2 is wide -> page 1 alone
        assert_eq!(spread(6, 2, true, wide), (2, None)); // the spread itself is alone
        assert_eq!(spread(6, 3, true, wide), (3, Some(4)));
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
}

