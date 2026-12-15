//! On-disk cover cache so covers keep showing without a network connection.
//! Files are keyed by the cover URL (FNV-1a hash) and hold the original image bytes.
use std::fs;
use std::path::{Path, PathBuf};

pub fn dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| ".".into()).join("TachiPi").join("covers")
}

fn fnv(s: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn file_in(dir: &Path, url: &str) -> PathBuf {
    dir.join(format!("{:016x}.img", fnv(url)))
}

pub fn read_in(dir: &Path, url: &str) -> Option<Vec<u8>> {
    fs::read(file_in(dir, url)).ok().filter(|b| !b.is_empty())
}

pub fn write_in(dir: &Path, url: &str, bytes: &[u8]) {
    if bytes.is_empty() || fs::create_dir_all(dir).is_err() {
        return;
    }
    let f = file_in(dir, url);
    let part = f.with_extension("part");
    if fs::write(&part, bytes).is_ok() {
        if fs::rename(&part, &f).is_err() {
            // Windows: rename-over fails while the previous cover is open
            // (the loopback image server reading it this instant) and the
            // write used to be silently dropped, leaving a stale cover
            // plus an orphaned .part. Remove + retry once; POSIX rename
            // replaces atomically and never reaches this branch.
            let _ = fs::remove_file(&f);
            let _ = fs::rename(&part, &f);
        }
    }
}

pub fn read(url: &str) -> Option<Vec<u8>> {
    read_in(&dir(), url)
}
pub fn write(url: &str, bytes: &[u8]) {
    write_in(&dir(), url, bytes)
}
#[cfg(test)]
pub fn remove(url: &str) {
    let _ = fs::remove_file(file_in(&dir(), url));
}

pub fn size() -> u64 {
    fs::read_dir(dir()).map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()).unwrap_or(0)
}

pub fn clear() {
    let _ = fs::remove_dir_all(dir());
}

/// Deletes cached files whose URL hash is not in `keep` (the library's
/// cover URLs). The proxy no longer caches non-library images, so this
/// only sweeps up files cached before that gate existed.
pub fn prune(keep: &std::collections::HashSet<String>) {
    let keep_files: std::collections::HashSet<String> =
        keep.iter().map(|u| format!("{:016x}.img", fnv(u))).collect();
    let Ok(rd) = fs::read_dir(dir()) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.ends_with(".img") && !keep_files.contains(&name) {
            let _ = fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_isolation() {
        let d = std::env::temp_dir().join(format!("tachipi-covers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        assert!(read_in(&d, "http://a/1").is_none());
        write_in(&d, "http://a/1", b"one");
        write_in(&d, "http://a/2", b"two");
        assert_eq!(read_in(&d, "http://a/1").unwrap(), b"one");
        assert_eq!(read_in(&d, "http://a/2").unwrap(), b"two");
        write_in(&d, "http://a/1", b"uno"); // overwrite = refresh
        assert_eq!(read_in(&d, "http://a/1").unwrap(), b"uno");
        let _ = fs::remove_dir_all(&d);
    }
}
