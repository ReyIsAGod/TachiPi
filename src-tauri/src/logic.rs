
//! Pure UI-independent logic ported from the old egui `app.rs`:
//! sidebar nav parsing, metadata refresh with dead-key healing, related-series
//! description parsing, and small helpers. No rendering code here.
//!
//! NOTE: the egui-era J2K library sorting (engine + criteria), chapter display
//! filtering, library search predicate, and reader spread/clamp helpers were
//! removed in the v1.2 cleanup: the frontend implements all of those itself,
//! so the Rust copies were dead code (kept alive only by their own tests).

use crate::covers;
use crate::db::{Chapter, Db};
use crate::source::{MangaEntry, Source};
use anyhow::Result;
use std::collections::HashSet;

pub const TABS: [&str; 9] = [
    "library", "recents", "history", "browse", "downloads", "livetv", "stats", "hidden", "settings",
];

/// Tabs that may be hidden from the sidebar. Settings (the way back) can never
/// be hidden; Hidden never gets a sidebar entry at all (it is opened from the
/// Library search "/hidden" or by triple-clicking the app name), so it is
/// excluded from the sidebar order entirely rather than merely un-hideable.
pub fn hideable(tab: &str) -> bool {
    tab != "settings" && tab != "hidden"
}

/// Whether a tab gets a sidebar entry. Hidden has none (see `hideable`).
pub fn in_sidebar(tab: &str) -> bool {
    tab != "hidden"
}

/// Parses the persisted sidebar settings into a full order (every tab exactly once)
/// and the set of hidden tabs. Unknown, duplicate or missing entries are tolerated
/// (missing tabs are appended in the default order); Settings/Hidden are never hidden.
pub fn parse_nav_order(order: Option<&str>, hidden: Option<&str>) -> (Vec<String>, HashSet<String>) {
    let mut ord: Vec<String> = vec![];
    if let Some(s) = order {
        for part in s.split(',') {
            let t = part.trim().to_string();
            if TABS.contains(&t.as_str()) && in_sidebar(&t) && !ord.contains(&t) {
                ord.push(t);
            }
        }
    }
    for t in TABS {
        if in_sidebar(t) && !ord.iter().any(|x| x == t) {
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
    TABS.iter().filter(|t| hidden.contains(**t)).copied().collect::<Vec<_>>().join(",")
}

/// Tabs shown in the sidebar, in sidebar order. Hidden never appears here
/// (it has no sidebar entry), even if a stale stored order still lists it.
pub fn visible_tabs(order: &[String], hidden: &HashSet<String>) -> Vec<String> {
    order.iter().filter(|t| !hidden.contains(*t) && in_sidebar(t)).cloned().collect()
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
pub fn refresh_meta_title(src: &dyn Source, key: &str, title: &str, current_cover: Option<String>) -> Result<(MangaEntry, bool)> {
    let mut e = match src.details(key) {
        Ok(e) => e,
        Err(err) => {
            // dead key (or a detail fetch that crashes — e.g. an extension
            // choking on an uninitialized episode URL): try to heal it by
            // exact-title search before giving up. A same-key hit still
            // refreshes the entry (its listing data may be complete when
            // the detail fetch is not).
            if !title.trim().is_empty() {
                if let Ok(Some(found)) = src.resolve_by_title(title) {
                    if !found.key.is_empty() {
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
        e.cover = current_cover.clone();
    }
    let mut cover_updated = false;
    if let Some(url) = e.cover.clone() {
        // Skip the re-download when the resolved cover URL is the one we
        // already stored AND its bytes are in the cache — refresh_meta_title
        // runs on every series open, and Suwayomi thumbnail generation is
        // a JVM round-trip even for an unchanged cover. A changed URL
        // (e.g. healed key) or a cache miss still fetches.
        let already_cached = current_cover.as_deref() == Some(url.as_str()) && covers::read(&url).is_some();
        if !already_cached {
            if let Ok(resp) = crate::source::client().get(&url).send().and_then(|r| r.error_for_status()).and_then(|r| r.bytes()) {
                if !resp.is_empty() {
                    covers::write(&url, &resp);
                    cover_updated = true;
                }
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
            s = r.trim_start_matches([':', ' ']).trim().to_string();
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
            .trim_end_matches(['.', ',', ';', ':'])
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
        let line = raw_line.trim().trim_start_matches([':', '-', '—', '–']);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{ChapterEntry, Listing};

    #[test]
    fn nav_defaults_when_unset() {
        let (order, hidden) = parse_nav_order(None, None);
        // Hidden has no sidebar entry, so the default order excludes it.
        let expected: Vec<String> = TABS.iter().filter(|t| in_sidebar(t)).map(|s| s.to_string()).collect();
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
        assert_eq!(order, vec!["browse", "library", "settings", "recents", "history", "downloads", "livetv", "stats"]);
        assert_eq!(hidden, HashSet::from(["downloads".to_string(), "history".to_string()]));
        assert!(!hidden.contains("settings"));
        assert!(!hidden.contains("hidden")); // Hidden has no sidebar entry at all
        assert_eq!(visible_tabs(&order, &hidden), vec!["browse", "library", "settings", "recents", "livetv", "stats"]);
        // encoding round-trips
        assert_eq!(parse_nav_order(Some(&encode_nav_order(&order)), Some(&encode_nav_hidden(&hidden))), (order.clone(), hidden.clone()));
    }

    #[test]
    fn nav_fallback_is_a_visible_tab() {
        // everything hideable hidden: only Settings remains (Hidden has no entry)
        let hidden: HashSet<String> = TABS.iter().copied().filter(|t| hideable(t)).map(|s| s.to_string()).collect();
        let all: Vec<String> = TABS.iter().map(|s| s.to_string()).collect();
        assert_eq!(visible_tabs(&all, &hidden), vec!["settings"]);
        assert_eq!(first_visible_tab(&all, &hidden), "settings");
        // first tab hidden at startup -> start on the next visible one
        let hidden2: HashSet<String> = HashSet::from(["library".to_string()]);
        assert_eq!(first_visible_tab(&all, &hidden2), "recents");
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
    }

    #[test]
    fn previous_means_older_chapters() {
        let mk = |id| Chapter { id, key: id.to_string(), name: format!("c{id}"), scanlator: String::new(), date: 0, read: false, last_page: 0, bookmark: false, progress_secs: 0, duration_secs: 0, filler: false, preview_url: String::new() };
        let list = vec![mk(4), mk(3), mk(2), mk(1)]; // newest first
        assert_eq!(previous_ids(&list, 1), vec![2, 1]); // before chapter 3: chapters 2 and 1
        assert!(previous_ids(&list, 3).is_empty());
        assert_eq!(previous_ids(&list, 0), vec![3, 2, 1]);
    }

    struct OneCover(String);
    impl Source for OneCover {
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
        let (e, updated) = refresh_meta_title(&OneCover(url.clone()), "k", "", None).unwrap();
        handle.join().unwrap();
        assert!(updated && e.cover.as_deref() == Some(url.as_str()));
        assert_eq!(covers::read(&url).unwrap(), b"COVER");
        // offline refresh: details still work (source is mocked) but the download fails -> old cover is kept
        let (_, updated) = refresh_meta_title(&OneCover(url.clone()), "k", "", None).unwrap();
        assert!(!updated);
        assert_eq!(covers::read(&url).unwrap(), b"COVER");
        covers::remove(&url);
    }

    /// A series whose stored key died (Suwayomi deleted the uncached row) must be
    /// re-resolved by exact-title search during a metadata refresh.
    struct DeadKey;
    impl Source for DeadKey {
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

    /// Extension detail fetch crashes ("lateinit property url …") but the
    /// series is still reachable by title search with the SAME key: the
    /// refresh must succeed from the listing entry instead of failing.
    struct CrashingDetails;
    impl Source for CrashingDetails {
        fn popular(&self, _: u32) -> Result<Listing> { unimplemented!() }
        fn latest(&self, _: u32) -> Result<Listing> { unimplemented!() }
        fn search(&self, _: &str, _: u32) -> Result<Listing> { unimplemented!() }
        fn details(&self, _: &str) -> Result<MangaEntry> {
            Err(anyhow::anyhow!("This source couldn't load this anime — one of its episodes has no playable URL yet (the extension returned it without one). Try another episode or a different source."))
        }
        fn resolve_by_title(&self, title: &str) -> anyhow::Result<Option<MangaEntry>> {
            Ok(Some(MangaEntry { key: "42".into(), title: title.into(), ..Default::default() }))
        }
        fn chapters(&self, _: &str) -> Result<Vec<ChapterEntry>> { unimplemented!() }
        fn pages(&self, _: &str, _: &str) -> Result<Vec<String>> { unimplemented!() }
    }

    #[test]
    fn refresh_meta_heals_crashing_details_by_title() {
        let (e, _) = refresh_meta_title(&CrashingDetails, "42", "Some Anime", Some("old-cover".into())).unwrap();
        assert_eq!(e.key, "42"); // same key, refreshed from the listing hit
        assert_eq!(e.cover.as_deref(), Some("old-cover")); // old cover kept
    }
}

