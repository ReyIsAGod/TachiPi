use crate::source::{ChapterEntry, MangaEntry};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::PathBuf;

pub struct Db(Connection);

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
}

#[derive(Clone, Debug)]
pub struct LibManga {
    pub id: i64,
    pub title: String,
    pub cover: Option<String>,
    pub unread: i64,
    pub total: i64,
    pub last_read: i64,
    pub added: i64,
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
}

#[derive(Clone, Debug)]
pub struct HistoryRow {
    pub manga_id: i64,
    pub title: String,
    pub cover: Option<String>,
    pub chapter: String,
    pub read_at: i64,
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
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
             CREATE TABLE IF NOT EXISTS sources(id TEXT PRIMARY KEY, name TEXT NOT NULL, lang TEXT NOT NULL);",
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
        Ok(Self(c))
    }

    pub fn setting(&self, k: &str) -> Option<String> {
        self.0.query_row("SELECT v FROM settings WHERE k=?", [k], |r| r.get(0)).optional().ok().flatten()
    }
    pub fn set_setting(&self, k: &str, v: &str) {
        let _ = self.0.execute("INSERT INTO settings(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v", [k, v]);
    }

    /// Remember source names/languages: they decide the download folder name ("Name (LANG)").
    pub fn save_sources(&self, list: &[crate::source::SourceInfo]) {
        for s in list {
            let _ = self.0.execute(
                "INSERT INTO sources(id,name,lang) VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET name=excluded.name, lang=excluded.lang",
                params![s.id, s.name, s.lang],
            );
        }
    }
    pub fn source_info(&self, id: &str) -> Option<(String, String)> {
        self.0.query_row("SELECT name,lang FROM sources WHERE id=?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional().ok().flatten()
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

    pub fn upsert_manga(&self, source: &str, m: &MangaEntry) -> Result<i64> {
        Ok(self.0.query_row(
            "INSERT INTO manga(source,key,title,cover) VALUES(?,?,?,?)
             ON CONFLICT(source,key) DO UPDATE SET title=excluded.title, cover=COALESCE(excluded.cover,cover)
             RETURNING id",
            params![source, m.key, m.title, m.cover],
            |r| r.get(0),
        )?)
    }

    pub fn update_details(&self, id: i64, m: &MangaEntry) {
        let _ = self.0.execute(
            "UPDATE manga SET title=COALESCE(NULLIF(?,''),title), cover=COALESCE(?,cover), description=?, author=?, artist=?, genres=?, status=? WHERE id=?",
            params![m.title, m.cover, m.description, m.author, m.artist, m.genres.join(", "), m.status, id],
        );
    }

    pub fn set_favorite(&self, id: i64, fav: bool) {
        let _ = self.0.execute(
            "UPDATE manga SET favorite=?, added_at=? WHERE id=?",
            params![fav as i64, if fav { now() } else { 0 }, id],
        );
    }

    pub fn manga(&self, id: i64) -> Option<Manga> {
        self.0
            .query_row(
                "SELECT id,source,key,title,cover,description,author,artist,genres,status,favorite FROM manga WHERE id=?",
                [id],
                |r| {
                    Ok(Manga {
                        id: r.get(0)?, source: r.get(1)?, key: r.get(2)?, title: r.get(3)?, cover: r.get(4)?,
                        description: r.get(5)?, author: r.get(6)?, artist: r.get(7)?, genres: r.get(8)?,
                        status: r.get(9)?, favorite: r.get::<_, i64>(10)? != 0,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn library(&self) -> Vec<LibManga> {
        let mut st = match self.0.prepare(
            "SELECT m.id,m.title,m.cover,m.added_at,
               (SELECT COUNT(*) FROM chapter c WHERE c.manga_id=m.id AND c.read=0),
               (SELECT COUNT(*) FROM chapter c WHERE c.manga_id=m.id),
               COALESCE((SELECT MAX(read_at) FROM chapter c WHERE c.manga_id=m.id),0)
             FROM manga m WHERE m.favorite=1",
        ) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map([], |r| {
            Ok(LibManga { id: r.get(0)?, title: r.get(1)?, cover: r.get(2)?, added: r.get(3)?, unread: r.get(4)?, total: r.get(5)?, last_read: r.get(6)? })
        })
        .map(|it| it.filter_map(|x| x.ok()).collect())
        .unwrap_or_default()
    }

    pub fn save_chapters(&self, manga_id: i64, chs: &[ChapterEntry]) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        for (i, c) in chs.iter().enumerate() {
            tx.execute(
                "INSERT INTO chapter(manga_id,key,name,number,scanlator,date,ord) VALUES(?,?,?,?,?,?,?)
                 ON CONFLICT(manga_id,key) DO UPDATE SET name=excluded.name, number=excluded.number,
                   scanlator=excluded.scanlator, date=excluded.date, ord=excluded.ord",
                params![manga_id, c.key, c.name, c.number, c.scanlator, c.date, i as i64],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn chapters(&self, manga_id: i64) -> Vec<Chapter> {
        let mut st = match self.0.prepare(
            "SELECT id,key,name,scanlator,date,read,last_page,bookmark FROM chapter WHERE manga_id=? ORDER BY ord ASC",
        ) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map([manga_id], |r| {
            Ok(Chapter { id: r.get(0)?, key: r.get(1)?, name: r.get(2)?, scanlator: r.get(3)?, date: r.get(4)?, read: r.get::<_, i64>(5)? != 0, last_page: r.get(6)?, bookmark: r.get::<_, i64>(7)? != 0 })
        })
        .map(|it| it.filter_map(|x| x.ok()).collect())
        .unwrap_or_default()
    }

    pub fn set_progress(&self, chapter_id: i64, page: i64, read: bool) {
        let _ = self.0.execute(
            "UPDATE chapter SET last_page=?, read=CASE WHEN ?=1 THEN 1 ELSE read END, read_at=? WHERE id=?",
            params![page, read as i64, now(), chapter_id],
        );
    }

    pub fn mark_read(&self, chapter_id: i64, read: bool) {
        let _ = self.0.execute(
            "UPDATE chapter SET read=?, last_page=0, read_at=CASE WHEN ?=1 THEN ? ELSE read_at END WHERE id=?",
            params![read as i64, read as i64, now(), chapter_id],
        );
    }

    /// Marks many chapters at once. Does not touch read_at, so bulk changes don't flood History.
    pub fn mark_ids(&self, ids: &[i64], read: bool) {
        if let Ok(tx) = self.0.unchecked_transaction() {
            for id in ids {
                let _ = tx.execute("UPDATE chapter SET read=?, last_page=0 WHERE id=?", params![read as i64, id]);
            }
            let _ = tx.commit();
        }
    }

    pub fn mark_all(&self, manga_id: i64, read: bool) {
        let _ = self.0.execute("UPDATE chapter SET read=?, last_page=0 WHERE manga_id=?", params![read as i64, manga_id]);
    }

    /// Bookmark/unbookmark one chapter. Deliberately independent of read state:
    /// bookmarking a read chapter (or an unread one) is allowed either way.
    pub fn set_bookmark(&self, chapter_id: i64, bookmark: bool) {
        let _ = self.0.execute("UPDATE chapter SET bookmark=? WHERE id=?", params![bookmark as i64, chapter_id]);
    }

    pub fn history(&self) -> Vec<HistoryRow> {
        let mut st = match self.0.prepare(
            "SELECT m.id,m.title,m.cover,c.name,c.read_at FROM chapter c JOIN manga m ON m.id=c.manga_id
             WHERE c.read_at>0 AND c.id=(SELECT id FROM chapter c2 WHERE c2.manga_id=m.id ORDER BY c2.read_at DESC LIMIT 1)
             ORDER BY c.read_at DESC LIMIT 100",
        ) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map([], |r| Ok(HistoryRow { manga_id: r.get(0)?, title: r.get(1)?, cover: r.get(2)?, chapter: r.get(3)?, read_at: r.get(4)? }))
            .map(|it| it.filter_map(|x| x.ok()).collect())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn library_flow() {
        let db = Db(Connection::open_in_memory().unwrap());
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
        let db = Db(Connection::open_in_memory().unwrap());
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

}
