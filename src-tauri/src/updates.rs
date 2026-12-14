//! "Check for updates": asks GitHub for the latest release of this repo and
//! compares its tag with the running version. Manual only — no background
//! polling, no telemetry. Comparison is numeric semver-ish (0.x friendly:
//! `v0.10.0` > `v0.9.0` > `v0.2.0`); prereleases are ignored because the
//! `/releases/latest` endpoint already skips them.
use anyhow::{anyhow, Result};
use serde_json::Value;

pub const RELEASES_URL: &str = "https://github.com/ReyIsAGod/TachiPi/releases";
pub const LATEST_API: &str = "https://api.github.com/repos/ReyIsAGod/TachiPi/releases/latest";

#[derive(Clone, Debug)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub url: String,
    pub body: String,
    pub published_at: String,
}

fn parse_version(tag: &str) -> Option<(u64, u64, u64)> {
    let t = tag.trim().trim_start_matches('v');
    let mut parts = [0u64; 3];
    for (i, p) in t.split('.').take(3).enumerate() {
        // tolerate "2-beta" style suffixes on a component
        let num: String = p.chars().take_while(|c| c.is_ascii_digit()).collect();
        parts[i] = num.parse().ok()?;
    }
    Some((parts[0], parts[1], parts[2]))
}

/// Is `candidate` strictly newer than `current`? Both may carry a `v` prefix.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(c), Some(n)) => c > n,
        _ => candidate.trim_start_matches('v') != current.trim_start_matches('v') && !candidate.is_empty(),
    }
}

fn parse_release(v: &Value) -> ReleaseInfo {
    let tag = v["tag_name"].as_str().unwrap_or_default().to_string();
    ReleaseInfo {
        version: tag.trim_start_matches('v').to_string(),
        tag,
        url: v["html_url"].as_str().unwrap_or(RELEASES_URL).to_string(),
        body: v["body"].as_str().unwrap_or_default().to_string(),
        published_at: v["published_at"].as_str().unwrap_or_default().to_string(),
    }
}

/// Fetches the latest published release. `current_version` is compared by
/// `is_newer`; callers decide what to show.
pub fn fetch_latest() -> Result<ReleaseInfo> {
    let v: Value = crate::source::client()
        .get(LATEST_API)
        .header("Accept", "application/vnd.github+json")
        .send()?
        .error_for_status()?
        .json()?;
    if v.get("tag_name").is_none() {
        return Err(anyhow!("no releases found"));
    }
    Ok(parse_release(&v))
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn newer_compares_numerically() {
        assert!(is_newer("v0.3.0", "0.2.0"));
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(!is_newer("v0.2.0", "0.2.0"));
        assert!(!is_newer("0.1.0", "0.2.0"));
        assert!(is_newer("v1.0.0", "0.9.9"));
        assert!(!is_newer("", "0.2.0"));
    }
    #[test]
    fn parse_release_reads_fields() {
        let v = serde_json::json!({
            "tag_name": "v0.3.0", "name": "TachiPi v0.3.0",
            "html_url": "https://github.com/ReyIsAGod/TachiPi/releases/tag/v0.3.0",
            "body": "notes", "published_at": "2026-01-01T00:00:00Z",
            "assets": [{"name": "TachiPi-0.3.0-windows-x64.zip", "browser_download_url": "https://example.com/x.zip"}]
        });
        let r = parse_release(&v);
        assert_eq!(r.version, "0.3.0");
        assert_eq!(r.tag, "v0.3.0");
        assert_eq!(r.url, "https://github.com/ReyIsAGod/TachiPi/releases/tag/v0.3.0");
        assert_eq!(r.body, "notes");
    }

}
