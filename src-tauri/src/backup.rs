//! Library backup: everything needed to recreate the library on another machine.
//!
//! Format (`.tachipi-backup.zip`): `library.json` — manga, chapters (with read
//! state/bookmarks/progress), categories, per-series reader settings, tracker
//! links, sources and settings — plus the cover cache files, so covers also
//! work offline after a restore. Downloaded chapter *files* are deliberately not
//! included (they are large and already sync via the downloads folder).
//!
//! Restore is additive-first: series are matched by (source, key) and reused when
//! present, otherwise re-created with their chapters and progress. Existing read
//! progress is never downgraded. Tracker tokens are restored too (they are part
//! of settings) — treat backup files as private.
use crate::db::{canonical_key, Db};
use anyhow::{anyhow, Result};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const FORMAT_VERSION: u64 = 1;

fn dump_table(db: &Db, sql: &str) -> Result<Value> {
    let mut st = db.0.prepare(sql)?;
    let cols: Vec<String> = st.column_names().iter().map(|s| s.to_string()).collect();
    let rows = st.query_map([], |r| {
        let mut o = serde_json::Map::new();
        for (i, c) in cols.iter().enumerate() {
            let v: Option<Value> = if let Ok(x) = r.get::<_, i64>(i) {
                Some(json!(x))
            } else if let Ok(x) = r.get::<_, f64>(i) {
                Some(json!(x))
            } else if let Ok(x) = r.get::<_, String>(i) {
                Some(json!(x))
            } else {
                None
            };
            o.insert(c.clone(), v.unwrap_or(Value::Null));
        }
        Ok(Value::Object(o))
    })?;
    Ok(Value::Array(rows.filter_map(|r| r.ok()).collect()))
}

fn tables(db: &Db) -> Result<Value> {
    Ok(json!({
        "manga": dump_table(db, "SELECT * FROM manga ORDER BY id")?,
        "chapter": dump_table(db, "SELECT * FROM chapter ORDER BY manga_id, ord")?,
        "category": dump_table(db, "SELECT * FROM category ORDER BY sort_order, id")?,
        "manga_reader": dump_table(db, "SELECT * FROM manga_reader ORDER BY manga_id")?,
        "novel_reader": dump_table(db, "SELECT * FROM novel_reader ORDER BY manga_id")?,
        "ln_repositories": dump_table(db, "SELECT * FROM ln_repositories ORDER BY added_at, url")?,
        "ln_plugins": dump_table(db, "SELECT * FROM ln_plugins ORDER BY id")?,
        "ln_repo_cache": dump_table(db, "SELECT * FROM ln_repo_cache ORDER BY url")?,
        "anime_repositories": dump_table(db, "SELECT * FROM anime_repositories ORDER BY added_at, url")?,
        "anime_extensions": dump_table(db, "SELECT * FROM anime_extensions ORDER BY pkg")?,
        "anime_repo_cache": dump_table(db, "SELECT * FROM anime_repo_cache ORDER BY url")?,
        "tracker_link": dump_table(db, "SELECT * FROM tracker_link ORDER BY manga_id, service")?,
        "hidden_sources": dump_table(db, "SELECT * FROM hidden_sources ORDER BY source").unwrap_or(Value::Null),
        "hidden_extensions": dump_table(db, "SELECT * FROM hidden_extensions ORDER BY kind, pkg").unwrap_or(Value::Null),
        "sources": dump_table(db, "SELECT * FROM sources ORDER BY id")?,
        "settings": dump_table(db, "SELECT * FROM settings ORDER BY k")?,
    }))
}

/// Writes a backup zip to `path`.
pub fn export_backup(path: &Path) -> Result<PathBuf> {
    let db = Db::open_existing()?;
    let body = json!({
        "format": "tachipi-backup",
        "version": FORMAT_VERSION,
        "created_unix": crate::db::now(),
        "app": env!("CARGO_PKG_VERSION"),
        "tables": tables(&db)?,
    });
    let bytes = serde_json::to_vec_pretty(&body)?;
    let mut zw = zip::ZipWriter::new(std::fs::File::create(path)?);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zw.start_file("library.json", opts)?;
    zw.write_all(&bytes)?;
    let cdir = crate::covers::dir();
    if let Ok(rd) = std::fs::read_dir(&cdir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().map(|x| x == "img").unwrap_or(false) {
                if let Ok(b) = std::fs::read(&p) {
                    let name = format!("covers/{}", p.file_name().unwrap().to_string_lossy());
                    zw.start_file(&name, opts)?;
                    zw.write_all(&b)?;
                }
            }
        }
    }
    zw.finish()?;
    Ok(path.to_path_buf())
}

fn s(v: &Value, k: &str) -> String {
    match &v[k] {
        Value::String(x) => x.clone(),
        Value::Null => String::new(),
        o => o.to_string(),
    }
}
fn i(v: &Value, k: &str) -> i64 {
    v[k].as_i64().unwrap_or(0)
}
fn f(v: &Value, k: &str) -> f64 {
    v[k].as_f64().unwrap_or(0.0)
}

#[derive(Default)]
struct Counts {
    manga: usize,
    chapters: usize,
    categories: usize,
    covers: usize,
}

fn restore_tables(db: &Db, t: &Value) -> Result<Counts> {
    let mut counts = Counts::default();
    let mut cat_ids: HashMap<i64, i64> = HashMap::new();
    if let Some(rows) = t["category"].as_array() {
        for r in rows {
            let name = s(r, "name");
            if name.trim().is_empty() { continue; }
            // Shelves are partition-scoped: a Hidden shelf restores as a
            // Hidden shelf (same name may exist in both partitions).
            let part_hidden = i(r, "hidden") != 0;
            let id = match db.create_category_scoped(&name, part_hidden) {
                Ok(id) => id,
                Err(_) => db.categories_in(part_hidden).into_iter().find(|c| c.name.eq_ignore_ascii_case(name.trim())).map(|c| c.id).unwrap_or(0),
            };
            if id != 0 {
                cat_ids.insert(i(r, "id"), id);
                counts.categories += 1;
            }
        }
    }
    // Matching is partition-aware: a backup Hidden row must never merge
    // into a main row (or vice versa).
    let mut by_canon: HashMap<(String, String, bool), i64> = HashMap::new();
    let mut by_key: HashMap<(String, String, bool), i64> = HashMap::new();
    for m in db.all_manga() {
        let (src, ttl) = canonical_key(&m.source, &m.title);
        by_canon.entry((src, ttl, m.hidden)).or_insert(m.id);
        by_key.entry((m.source.clone(), m.key.clone(), m.hidden)).or_insert(m.id);
    }
    let mut id_map: HashMap<i64, i64> = HashMap::new();
    if let Some(rows) = t["manga"].as_array() {
        for r in rows {
            let src = s(r, "source");
            let key = s(r, "key");
            let title = s(r, "title");
            if src.is_empty() || key.is_empty() || title.is_empty() { continue; }
            let cat = cat_ids.get(&i(r, "category_id")).copied().unwrap_or(0);
            let cover = r["cover"].as_str().filter(|x| !x.is_empty());
            let part_hidden = i(r, "hidden") != 0;
            let (csrc, cttl) = canonical_key(&src, &title);
            let live = by_key.get(&(src.clone(), key.clone(), part_hidden)).copied()
                .or_else(|| by_canon.get(&(csrc, cttl, part_hidden)).copied());
            let id = match live {
                Some(id) => {
                    let _ = db.0.execute(
                        "UPDATE manga SET key=?, title=?, cover=?, description=?, author=?, artist=?, genres=?, status=?, favorite=?, added_at=?, category_id=?, auto_download=?, season_number=?, hidden=? WHERE id=?",
                        rusqlite::params![key, title, cover, s(r, "description"), s(r, "author"), s(r, "artist"), s(r, "genres"), s(r, "status"), i(r, "favorite"), i(r, "added_at"), cat, i(r, "auto_download"), f(r, "season_number"), part_hidden as i64, id],
                    );
                    id
                }
                None => {
                    let new_id = db.0.query_row(
                        "INSERT INTO manga(source,key,title,cover,description,author,artist,genres,status,favorite,added_at,category_id,auto_download,season_number,hidden) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) RETURNING id",
                        rusqlite::params![src, key, title, cover, s(r, "description"), s(r, "author"), s(r, "artist"), s(r, "genres"), s(r, "status"), i(r, "favorite"), i(r, "added_at"), cat, i(r, "auto_download"), f(r, "season_number"), part_hidden as i64],
                        |row| row.get::<_, i64>(0),
                    )?;
                    by_key.insert((src.clone(), key.clone(), part_hidden), new_id);
                    new_id
                }
            };
            id_map.insert(i(r, "id"), id);
            counts.manga += 1;
        }
    }
    if let Some(rows) = t["chapter"].as_array() {
        for r in rows {
            let Some(&live_manga) = id_map.get(&i(r, "manga_id")) else { continue };
            let ckey = s(r, "key");
            if ckey.is_empty() { continue; }
            let exists: bool = db.0.query_row("SELECT 1 FROM chapter WHERE manga_id=? AND key=?", rusqlite::params![live_manga, ckey], |_| Ok(())).optional().map(|o| o.is_some()).unwrap_or(false);
            if exists {
                let _ = db.0.execute(
                    "UPDATE chapter SET name=?, number=?, scanlator=?, date=?, ord=?,
                     read=MAX(read,?), last_page=MAX(last_page,?), read_at=MAX(read_at,?), bookmark=MAX(bookmark,?),
                     progress_secs=MAX(progress_secs,?), duration_secs=MAX(duration_secs,?), filler=?, preview_url=? WHERE manga_id=? AND key=?",
                    rusqlite::params![s(r, "name"), f(r, "number"), s(r, "scanlator"), i(r, "date"), i(r, "ord"), i(r, "read"), i(r, "last_page"), i(r, "read_at"), i(r, "bookmark"), i(r, "progress_secs"), i(r, "duration_secs"), i(r, "filler"), s(r, "preview_url"), live_manga, ckey],
                );
            } else {
                db.0.execute(
                    "INSERT INTO chapter(manga_id,key,name,number,scanlator,date,ord,read,last_page,read_at,bookmark,progress_secs,duration_secs,filler,preview_url) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                    rusqlite::params![live_manga, ckey, s(r, "name"), f(r, "number"), s(r, "scanlator"), i(r, "date"), i(r, "ord"), i(r, "read"), i(r, "last_page"), i(r, "read_at"), i(r, "bookmark"), i(r, "progress_secs"), i(r, "duration_secs"), i(r, "filler"), s(r, "preview_url")],
                )?;
                counts.chapters += 1;
            }
        }
    }
    Ok(counts)
}


pub fn restore_rest(db: &Db, t: &Value, id_map: &HashMap<i64, i64>) {
    // Light-novel repositories/plugins/cache ride along (plugin JS is NOT
    // embedded: bundles re-download from their stored URLs on demand).
    if let Some(rows) = t["ln_repositories"].as_array() {
        for r in rows {
            let url = s(r, "url");
            if !url.trim().is_empty() {
                let _ = db.0.execute(
                    "INSERT INTO ln_repositories(url,enabled,added_at) VALUES(?,?,?) ON CONFLICT(url) DO UPDATE SET enabled=excluded.enabled",
                    rusqlite::params![url, i(r, "enabled"), i(r, "added_at")],
                );
            }
        }
    }
    if let Some(rows) = t["ln_plugins"].as_array() {
        for r in rows {
            let id = s(r, "id");
            if !id.trim().is_empty() {
                db.upsert_ln_plugin(&id, &s(r, "name"), &s(r, "site"), &s(r, "lang"), &s(r, "version"), &s(r, "url"), &s(r, "icon_url"), &s(r, "custom_js"), &s(r, "custom_css"), &s(r, "repo_url"));
            }
        }
    }
    if let Some(rows) = t["ln_repo_cache"].as_array() {
        for r in rows {
            let url = s(r, "url");
            if !url.trim().is_empty() {
                db.set_ln_repo_cache(&url, &s(r, "json"));
            }
        }
    }
    // Anime repositories/extensions/cache ride along the same way (APK files
    // are NOT embedded: they re-download from their stored repo/index on
    // demand, exactly like LN plugin bundles).
    if let Some(rows) = t["anime_repositories"].as_array() {
        for r in rows {
            let url = s(r, "url");
            if !url.trim().is_empty() {
                let _ = db.0.execute(
                    "INSERT INTO anime_repositories(url,enabled,added_at) VALUES(?,?,?) ON CONFLICT(url) DO UPDATE SET enabled=excluded.enabled",
                    rusqlite::params![url, i(r, "enabled"), i(r, "added_at")],
                );
            }
        }
    }
    if let Some(rows) = t["anime_extensions"].as_array() {
        for r in rows {
            let pkg = s(r, "pkg");
            if !pkg.trim().is_empty() {
                let _ = db.upsert_anime_extension(&pkg, &s(r, "name"), &s(r, "lang"), &s(r, "version"), i(r, "code"), &s(r, "apk"), i(r, "nsfw") != 0, &s(r, "repo_url"), &s(r, "sources_json"));
            }
        }
    }
    if let Some(rows) = t["anime_repo_cache"].as_array() {
        for r in rows {
            let url = s(r, "url");
            if !url.trim().is_empty() {
                db.set_anime_repo_cache(&url, &s(r, "json"));
            }
        }
    }
    if let Some(rows) = t["novel_reader"].as_array() {
        for r in rows {
            if let Some(&live) = id_map.get(&i(r, "manga_id")) {
                db.set_novel_reader(live, i(r, "font_size"), f(r, "line_height"), i(r, "width"));
            }
        }
    }
    if let Some(rows) = t["manga_reader"].as_array() {
        for r in rows {
            if let Some(&live) = id_map.get(&i(r, "manga_id")) {
                db.set_manga_reader(live, &s(r, "mode"), i(r, "rtl") != 0, i(r, "dual") != 0);
            }
        }
    }
    if let Some(rows) = t["tracker_link"].as_array() {
        for r in rows {
            if let Some(&live) = id_map.get(&i(r, "manga_id")) {
                db.set_tracker_link(live, &s(r, "service"), &s(r, "remote_id"), &s(r, "remote_title"));
            }
        }
    }
    if let Some(rows) = t["settings"].as_array() {
        for r in rows {
            let k = s(r, "k");
            // dl_dir is an absolute path in the BACKUP MACHINE's OS syntax
            // (e.g. C:\Users\... from Windows): restoring it verbatim on
            // Linux/macOS pointed downloads at a nonsense path (and vice
            // versa). Keep this machine's own downloads folder instead —
            // the user can repoint it in Settings after a cross-machine
            // restore, exactly as after a fresh install.
            if !k.is_empty() && k != "dl_dir" && k != "hidden_dl_dir" {
                db.set_setting(&k, &s(r, "v"));
            }
        }
    }
    if let Some(rows) = t["sources"].as_array() {
        for r in rows {
            let _ = db.0.execute(
                "INSERT INTO sources(id,name,lang,ext_pkg) VALUES(?,?,?,?) ON CONFLICT(id) DO UPDATE SET name=excluded.name, lang=excluded.lang, ext_pkg=excluded.ext_pkg",
                rusqlite::params![s(r, "id"), s(r, "name"), s(r, "lang"), s(r, "ext_pkg")],
            );
        }
    }
    // Hidden-partition ownership marks ride along (sources + extensions).
    if let Some(rows) = t["hidden_sources"].as_array() {
        for r in rows {
            let src = s(r, "source");
            if !src.trim().is_empty() {
                db.set_source_partition(&src, &s(r, "ext_pkg"), true);
            }
        }
    }
    if let Some(rows) = t["hidden_extensions"].as_array() {
        for r in rows {
            let (pkg, kind) = (s(r, "pkg"), s(r, "kind"));
            if !pkg.trim().is_empty() && !kind.trim().is_empty() {
                db.set_extension_partition(&pkg, &kind, true);
            }
        }
    }
}

pub fn restore_backup(path: &Path) -> Result<String> {
    let mut ar = zip::ZipArchive::new(std::fs::File::open(path)?)?;
    let mut json_bytes = Vec::new();
    {
        let mut f = ar.by_name("library.json").map_err(|_| anyhow!("not a TachiPi backup (library.json missing)"))?;
        f.read_to_end(&mut json_bytes)?;
    }
    let body: Value = serde_json::from_slice(&json_bytes)?;
    if body["format"].as_str() != Some("tachipi-backup") {
        return Err(anyhow!("not a TachiPi backup"));
    }
    if body["version"].as_u64().unwrap_or(0) > FORMAT_VERSION {
        return Err(anyhow!("backup was made by a newer TachiPi — update the app first"));
    }
    let db = Db::open_existing()?;
    let t = &body["tables"];
    let mut counts = restore_tables(&db, t)?;
    let id_map: HashMap<i64, i64> = {
        // rebuild from the restored state via the same matching restore_tables used
        // (two lookup maps built once — was a full all_manga() scan per row)
        let live = db.all_manga();
        let by_key: HashMap<(String, String, bool), i64> = live.iter().map(|x| ((x.source.clone(), x.key.clone(), x.hidden), x.id)).collect();
        let by_canon: HashMap<(String, String, bool), i64> = live.iter().map(|x| {
            let (a, b) = canonical_key(&x.source, &x.title);
            ((a, b, x.hidden), x.id)
        }).collect();
        let mut m = HashMap::new();
        if let Some(rows) = t["manga"].as_array() {
            for r in rows {
                let part_hidden = i(r, "hidden") != 0;
                let (csrc, cttl) = canonical_key(&s(r, "source"), &s(r, "title"));
                let found = by_key.get(&(s(r, "source"), s(r, "key"), part_hidden)).copied()
                    .or_else(|| by_canon.get(&(csrc, cttl, part_hidden)).copied());
                if let Some(id) = found {
                    m.insert(i(r, "id"), id);
                }
            }
        }
        m
    };
    restore_rest(&db, t, &id_map);
    // A restore can reintroduce duplicate rows: re-run the startup heals
    // on next launch.
    db.set_setting("heals_done_v1", "0");
    let cdir = crate::covers::dir();
    for idx in 0..ar.len() {
        let mut f = ar.by_index(idx)?;
        let name = f.name().to_string();
        if let Some(rest) = name.strip_prefix("covers/") {
            if rest.contains('/') || rest.contains('\\') || !rest.ends_with(".img") {
                continue;
            }
            std::fs::create_dir_all(&cdir)?;
            let mut buf = Vec::new();
            f.read_to_end(&mut buf)?;
            if !buf.is_empty() {
                std::fs::write(cdir.join(rest), &buf)?;
                counts.covers += 1;
            }
        }
    }
    Ok(format!(
        "Restored {} series ({} new chapters), {} categories, {} covers",
        counts.manga, counts.chapters, counts.categories, counts.covers
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backup_roundtrip_restores_progress() {
        let db = Db::open_in_memory_for_test();
        let a = db.upsert_manga("mangadex", &crate::source::MangaEntry { key: "k1".into(), title: "Frieren".into(), ..Default::default() }).unwrap();
        db.set_favorite(a, true);
        db.save_chapters(a, &[crate::source::ChapterEntry { key: "c1".into(), name: "Ch. 1".into(), ..Default::default() }]).unwrap();
        let chs = db.chapters(a);
        db.set_progress(chs[0].id, 5, true);
        let t = tables(&db).unwrap();
        let db2 = Db::open_in_memory_for_test();
        let counts = restore_tables(&db2, &t).unwrap();
        assert_eq!(counts.manga, 1);
        assert_eq!(counts.chapters, 1);
        let lib = db2.library();
        assert_eq!(lib.len(), 1);
        assert_eq!(lib[0].unread, 0);
        assert_eq!(db2.read_chapter_count(lib[0].id), 1);
    }
}
