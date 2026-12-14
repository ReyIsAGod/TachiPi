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
    pub asset_url: Option<String>,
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

/// Preferred download asset suffixes (installer first, then portable)
/// for an OS/arch pair. Exact-arch on Linux/macOS — offering an x86_64
/// .deb to an ARM64 Linux machine (or any first-listed asset to an
/// unsupported platform, as the old fallback did) installs the wrong
/// build or fails cryptically. Windows is the one exception: there is
/// no ARM64 Windows build, and the x64 installer/portable run there
/// under emulation, so any Windows arch maps to the x64 pair.
fn asset_suffixes_for(os: &str, arch: &str) -> &'static [&'static str] {
    match (os, arch) {
        ("windows", _) => &["windows-x64-setup.exe", "windows-x64.zip"],
        ("linux", "x86_64") => &["linux-x64.deb", "linux-x64.tar.gz"],
        ("linux", "aarch64") => &["linux-arm64.deb", "linux-arm64.tar.gz"],
        ("macos", "aarch64") => &["macos-arm64.pkg", "macos-arm64.tar.gz"],
        ("macos", "x86_64") => &["macos-x64.pkg", "macos-x64.tar.gz"],
        _ => &[],
    }
}

/// Preferred download asset: the executable installer for this platform,
/// falling back to the portable zip/tarball (older releases). `None`
/// when the release has no build for this platform — never an unrelated
/// asset (the UI then links to the release page generically).
fn pick_asset_for(v: &Value, os: &str, arch: &str) -> Option<String> {
    let assets = v["assets"].as_array()?;
    let name = |a: &Value| a["name"].as_str().unwrap_or_default().to_string();
    let url = |a: &Value| a["browser_download_url"].as_str().map(String::from);
    for suffix in asset_suffixes_for(os, arch) {
        if let Some(a) = assets.iter().find(|a| name(a).ends_with(suffix)) {
            if let Some(u) = url(a) {
                return Some(u);
            }
        }
    }
    None
}

fn pick_asset(v: &Value) -> Option<String> {
    pick_asset_for(v, std::env::consts::OS, std::env::consts::ARCH)
}

fn parse_release(v: &Value) -> ReleaseInfo {
    let tag = v["tag_name"].as_str().unwrap_or_default().to_string();
    let asset = pick_asset(v);
    ReleaseInfo {
        version: tag.trim_start_matches('v').to_string(),
        tag,
        url: v["html_url"].as_str().unwrap_or(RELEASES_URL).to_string(),
        body: v["body"].as_str().unwrap_or_default().to_string(),
        asset_url: asset,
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
    fn parse_release_reads_assets() {
        let v = serde_json::json!({
            "tag_name": "v0.3.0", "name": "TachiPi v0.3.0",
            "html_url": "https://github.com/ReyIsAGod/TachiPi/releases/tag/v0.3.0",
            "body": "notes", "published_at": "2026-01-01T00:00:00Z",
            "assets": [{"name": "TachiPi-0.3.0-windows-x64.zip", "browser_download_url": "https://example.com/x.zip"}]
        });
        let r = parse_release(&v);
        assert_eq!(r.version, "0.3.0");
        // Host-independent: ask for the Windows build explicitly.
        assert_eq!(pick_asset_for(&v, "windows", "x86_64").as_deref(), Some("https://example.com/x.zip"));
        // No Linux build in this release: never fall back to an
        // unrelated platform's asset.
        assert!(pick_asset_for(&v, "linux", "x86_64").is_none());
        assert!(pick_asset_for(&v, "macos", "aarch64").is_none());
    }
    #[test]
    fn parse_release_prefers_installers() {
        let v = serde_json::json!({
            "tag_name": "v0.4.3", "name": "TachiPi v0.4.3",
            "assets": [
                {"name": "TachiPi-0.4.3-windows-x64.zip", "browser_download_url": "https://e/zip"},
                {"name": "TachiPi-0.4.3-windows-x64-setup.exe", "browser_download_url": "https://e/setup.exe"},
                {"name": "TachiPi-0.4.3-linux-x64.deb", "browser_download_url": "https://e/deb"},
                {"name": "TachiPi-0.4.3-linux-arm64.deb", "browser_download_url": "https://e/deb-arm"},
                {"name": "TachiPi-0.4.3-macos-arm64.pkg", "browser_download_url": "https://e/pkg"},
                {"name": "TachiPi-0.4.3-macos-x64.pkg", "browser_download_url": "https://e/pkg-x64"}
            ]
        });
        // Installer beats portable; exact arch per platform.
        assert_eq!(pick_asset_for(&v, "windows", "x86_64").as_deref(), Some("https://e/setup.exe"));
        assert_eq!(pick_asset_for(&v, "windows", "aarch64").as_deref(), Some("https://e/setup.exe"));
        assert_eq!(pick_asset_for(&v, "linux", "x86_64").as_deref(), Some("https://e/deb"));
        assert_eq!(pick_asset_for(&v, "linux", "aarch64").as_deref(), Some("https://e/deb-arm"));
        assert_eq!(pick_asset_for(&v, "macos", "aarch64").as_deref(), Some("https://e/pkg"));
        assert_eq!(pick_asset_for(&v, "macos", "x86_64").as_deref(), Some("https://e/pkg-x64"));
        // Unsupported platform/arch: no asset at all (no arbitrary pick).
        assert!(pick_asset_for(&v, "freebsd", "x86_64").is_none());
        assert!(pick_asset_for(&v, "linux", "x86").is_none());
        assert!(pick_asset_for(&v, "macos", "x86").is_none());
    }
}
