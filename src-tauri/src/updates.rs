//! "Check for updates": asks GitHub for the latest release of this repo and
//! compares its tag with the running version. Checked on startup (when the
//! setting is on) and from Settings → About; the About section offers an
//! in-app Download & install of the platform installer asset (Windows
//! Inno Setup exe, Linux .deb, macOS DMG). Comparison is numeric semver-ish
//! (0.x friendly: `v0.10.0` > `v0.9.0` > `v0.2.0`); prereleases are ignored
//! because the `/releases/latest` endpoint already skips them.
use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use std::io::{Read, Write};
use std::path::Path;

pub const RELEASES_URL: &str = "https://github.com/ReyIsAGod/TachiPi/releases";
pub const LATEST_API: &str = "https://api.github.com/repos/ReyIsAGod/TachiPi/releases/latest";

#[derive(Clone, Debug)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub url: String,
    pub body: String,
    pub published_at: String,
    /// Installer asset for this platform (empty when the release has none).
    pub asset_name: String,
    pub asset_url: String,
    pub asset_size: u64,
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

/// Picks the downloadable installer asset matching (os, arch) from a
/// release's assets array. Names follow the release workflow:
/// `TachiPi-<ver>-windows-x64-setup.exe`, `TachiPi-<ver>-linux-<arch>.deb`
/// (or `.tar.gz` for portable installs), `TachiPi-<ver>-macos-<arch>.dmg`.
/// `portable` (Linux only) selects the tarball over the .deb.
fn pick_asset(
    assets: &Value,
    os: &str,
    arch: &str,
    portable: bool,
) -> Option<(String, String, u64)> {
    let list = assets.as_array()?;
    let want = |suffix: &str| {
        list.iter().find_map(|a| {
            let name = a["name"].as_str()?;
            if !name.ends_with(suffix) {
                return None;
            }
            Some((
                name.to_string(),
                a["browser_download_url"].as_str()?.to_string(),
                a["size"].as_u64().unwrap_or(0),
            ))
        })
    };
    match (os, arch) {
        ("windows", "x86_64") => want("-windows-x64-setup.exe"),
        ("macos", "aarch64") => want("-macos-arm64.dmg"),
        ("macos", "x86_64") => want("-macos-x64.dmg"),
        ("linux", "x86_64") => {
            if portable {
                want("-linux-x64.tar.gz")
            } else {
                want("-linux-x64.deb")
            }
        }
        ("linux", "aarch64") => {
            if portable {
                want("-linux-arm64.tar.gz")
            } else {
                want("-linux-arm64.deb")
            }
        }
        _ => None,
    }
}

fn parse_release(v: &Value) -> ReleaseInfo {
    let tag = v["tag_name"].as_str().unwrap_or_default().to_string();
    // Linux installs from /usr or /opt (the .deb layout) update via .deb;
    // a loose portable binary updates by replacing itself from the tarball.
    let portable = std::env::consts::OS == "linux"
        && std::env::current_exe()
            .map(|p| !(p.starts_with("/usr") || p.starts_with("/opt")))
            .unwrap_or(false);
    let (asset_name, asset_url, asset_size) = pick_asset(
        v.get("assets").unwrap_or(&Value::Null),
        std::env::consts::OS,
        std::env::consts::ARCH,
        portable,
    )
    .unwrap_or_default();
    ReleaseInfo {
        version: tag.trim_start_matches('v').to_string(),
        tag,
        url: v["html_url"].as_str().unwrap_or(RELEASES_URL).to_string(),
        body: v["body"].as_str().unwrap_or_default().to_string(),
        published_at: v["published_at"].as_str().unwrap_or_default().to_string(),
        asset_name,
        asset_url,
        asset_size,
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

fn emit_progress(app: &tauri::AppHandle, phase: &str, downloaded: u64, total: u64, version: &str) {
    use tauri::Emitter;
    let _ = app.emit(
        "update-progress",
        serde_json::json!({
            "phase": phase, "downloaded": downloaded, "total": total, "version": version,
        }),
    );
}

/// Streams `url` to `dest`, emitting "update-progress" (downloading phase)
/// roughly every 256 KB. Verifies the byte count against the asset size.
fn download_asset(
    app: &tauri::AppHandle,
    url: &str,
    dest: &Path,
    expected: u64,
    version: &str,
) -> Result<()> {
    // Dedicated client: the shared source client caps a whole request at
    // 30 s, which a slow 30 MB installer download can exceed. This one
    // allows an hour overall but only 30 s to connect.
    let client = reqwest::blocking::Client::builder()
        .user_agent("TachiPi/0.1 (+desktop reader)")
        .connect_timeout(std::time::Duration::from_secs(30))
        .timeout(std::time::Duration::from_secs(3600))
        .build()?;
    let mut resp = client.get(url).send()?.error_for_status()?;
    let total = resp.content_length().unwrap_or(expected);
    let mut file = std::fs::File::create(dest)
        .with_context(|| format!("creating {}", dest.display()))?;
    emit_progress(app, "downloading", 0, total, version);
    let mut buf = [0u8; 64 * 1024];
    let mut done: u64 = 0;
    let mut last_emit: u64 = 0;
    loop {
        let n = resp.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        done += n as u64;
        if done - last_emit >= 256 * 1024 {
            last_emit = done;
            emit_progress(app, "downloading", done, total, version);
        }
    }
    file.flush()?;
    emit_progress(app, "downloading", done, total, version);
    if expected > 0 && done != expected {
        return Err(anyhow!(
            "download incomplete: got {done} of {expected} bytes"
        ));
    }
    Ok(())
}

fn exit_soon(app: &tauri::AppHandle, millis: u64) {
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(millis));
        app.exit(0);
    });
}

/// Downloads the latest release's installer for this platform to the temp
/// folder and launches it. Returns a user-facing status message; on
/// Windows/macOS/Linux the app exits (and relaunches where the platform
/// allows) so the installer can replace the running binary.
pub fn download_and_install(app: &tauri::AppHandle) -> Result<String> {
    let rel = fetch_latest()?;
    if !is_newer(&rel.tag, current_version()) {
        return Err(anyhow!(
            "You're already on the latest version ({})",
            current_version()
        ));
    }
    if rel.asset_url.is_empty() {
        return Err(anyhow!(
            "No installer download for this platform in release {} — open the release notes to download from GitHub",
            rel.tag
        ));
    }
    let dir = std::env::temp_dir().join("tachipi-update");
    std::fs::create_dir_all(&dir)?;
    let file_name = Path::new(&rel.asset_name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("tachipi-update")
        .to_string();
    let dest = dir.join(&file_name);
    download_asset(app, &rel.asset_url, &dest, rel.asset_size, &rel.version)?;
    emit_progress(app, "installing", rel.asset_size, rel.asset_size, &rel.version);
    launch_installer(app, &dest, &rel)
}

#[cfg(target_os = "windows")]
fn launch_installer(app: &tauri::AppHandle, path: &Path, rel: &ReleaseInfo) -> Result<String> {
    // Per-user Inno install (PrivilegesRequired=lowest, no UAC). Silent +
    // /NORESTART (no system reboot): Inno closes the running app via
    // Restart Manager while replacing files; exit_soon covers the race
    // where it hasn't yet. The setup's [Run] postinstall entry (no
    // skipifsilent flag) launches the new build when the installer
    // finishes, so the update restarts TachiPi on its own.
    std::process::Command::new(path)
        .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"])
        .spawn()
        .context("launching the installer")?;
    exit_soon(app, 2000);
    Ok(format!(
        "Installing TachiPi {}… TachiPi will close and relaunch on the new version.",
        rel.version
    ))
}

#[cfg(target_os = "macos")]
fn launch_installer(app: &tauri::AppHandle, path: &Path, rel: &ReleaseInfo) -> Result<String> {
    match install_macos_dmg(path) {
        Ok(dest_app) => {
            let _ = std::process::Command::new("open")
                .args(["-n", &dest_app])
                .spawn();
            exit_soon(app, 800);
            Ok(format!(
                "Installing TachiPi {}… TachiPi will relaunch on the new version.",
                rel.version
            ))
        }
        Err(_) => {
            let _ = std::process::Command::new("open").arg(path).spawn();
            Ok(format!(
                "Downloaded TachiPi {} — opened the disk image; drag TachiPi.app to Applications to finish.",
                rel.version
            ))
        }
    }
}

#[cfg(target_os = "macos")]
fn install_macos_dmg(path: &Path) -> Result<String> {
    let mount = std::env::temp_dir().join("tachipi-update-mount");
    let _ = std::fs::create_dir_all(&mount);
    let st = std::process::Command::new("hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
        .arg(&mount)
        .arg(path)
        .status()?;
    if !st.success() {
        return Err(anyhow!("could not mount the update disk image"));
    }
    let result = (|| -> Result<String> {
        let app_src = std::fs::read_dir(&mount)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| p.extension().map(|x| x == "app").unwrap_or(false))
            .ok_or_else(|| anyhow!("no .app found in the update image"))?;
        let app_name = app_src
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let home_apps = dirs::home_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("~"))
            .join("Applications")
            .join(&app_name);
        let mut last_err: Option<anyhow::Error> = None;
        for dest in [std::path::PathBuf::from("/Applications").join(&app_name), home_apps] {
            let _ = std::process::Command::new("rm")
                .args(["-rf"])
                .arg(&dest)
                .status();
            match std::process::Command::new("ditto").arg(&app_src).arg(&dest).status() {
                Ok(s) if s.success() => return Ok(dest.to_string_lossy().to_string()),
                Ok(_) => {
                    last_err = Some(anyhow!(
                        "copying {} to {} failed",
                        app_src.display(),
                        dest.display()
                    ))
                }
                Err(e) => last_err = Some(anyhow!("copying the app failed: {e}")),
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("copying the app failed")))
    })();
    let _ = std::process::Command::new("hdiutil")
        .args(["detach", "-force"])
        .arg(&mount)
        .status();
    result
}

#[cfg(all(unix, not(target_os = "macos")))]
fn launch_installer(app: &tauri::AppHandle, path: &Path, rel: &ReleaseInfo) -> Result<String> {
    if path.extension().map(|e| e == "deb").unwrap_or(false) {
        match std::process::Command::new("pkexec")
            .arg("apt-get")
            .arg("install")
            .arg("-y")
            .arg(path)
            .status()
        {
            Ok(st) if st.success() => {
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe).spawn();
                }
                exit_soon(app, 800);
                return Ok(format!(
                    "Installing TachiPi {}… TachiPi will relaunch on the new version.",
                    rel.version
                ));
            }
            _ => {
                let _ = std::process::Command::new("xdg-open").arg(path).spawn();
                return Ok(format!(
                    "Downloaded TachiPi {} — opened the .deb installer; follow its prompts to finish.",
                    rel.version
                ));
            }
        }
    }
    // Portable tarball: replace the running binary, then relaunch.
    install_linux_tarball(path)?;
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).spawn();
    }
    exit_soon(app, 800);
    Ok(format!(
        "Installing TachiPi {}… TachiPi will relaunch on the new version.",
        rel.version
    ))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn install_linux_tarball(path: &Path) -> Result<()> {
    let file = std::fs::File::open(path)?;
    let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let exe = std::env::current_exe()?;
    for entry in ar.entries()? {
        let mut entry = entry?;
        let is_bin = entry
            .path()
            .map(|p| {
                p.file_name()
                    .map(|n| n == "tachipi")
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if is_bin {
            let tmp = exe.with_extension("tachipi-new");
            {
                let mut out = std::fs::File::create(&tmp)?;
                std::io::copy(&mut entry, &mut out)?;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
            }
            // rename(2) over a running binary is fine on Linux.
            std::fs::rename(&tmp, &exe).context("replacing the running binary")?;
            return Ok(());
        }
    }
    Err(anyhow!(
        "the tachipi binary was not found in the downloaded archive"
    ))
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux"
)))]
fn launch_installer(_app: &tauri::AppHandle, _path: &Path, _rel: &ReleaseInfo) -> Result<String> {
    Err(anyhow!(
        "in-app install is not available on this platform — download the update from GitHub"
    ))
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
    fn pick_asset_selects_platform_installer() {
        let v = serde_json::json!([
            {"name": "TachiPi-1.0.0-windows-x64.zip", "browser_download_url": "https://example.com/win.zip", "size": 10},
            {"name": "TachiPi-1.0.0-windows-x64-setup.exe", "browser_download_url": "https://example.com/win-setup.exe", "size": 11},
            {"name": "TachiPi-1.0.0-linux-x64.deb", "browser_download_url": "https://example.com/linux.deb", "size": 12},
            {"name": "TachiPi-1.0.0-linux-x64.tar.gz", "browser_download_url": "https://example.com/linux.tar.gz", "size": 13},
            {"name": "TachiPi-1.0.0-linux-arm64.deb", "browser_download_url": "https://example.com/linux-arm.deb", "size": 14},
            {"name": "TachiPi-1.0.0-macos-arm64.dmg", "browser_download_url": "https://example.com/mac-arm.dmg", "size": 15},
            {"name": "TachiPi-1.0.0-macos-x64.dmg", "browser_download_url": "https://example.com/mac-x64.dmg", "size": 16}
        ]);
        let get = |os: &str, arch: &str, portable: bool| {
            pick_asset(&v, os, arch, portable).map(|a| a.0)
        };
        assert_eq!(
            get("windows", "x86_64", false).as_deref(),
            Some("TachiPi-1.0.0-windows-x64-setup.exe")
        );
        assert_eq!(
            get("linux", "x86_64", false).as_deref(),
            Some("TachiPi-1.0.0-linux-x64.deb")
        );
        assert_eq!(
            get("linux", "x86_64", true).as_deref(),
            Some("TachiPi-1.0.0-linux-x64.tar.gz")
        );
        assert_eq!(
            get("linux", "aarch64", false).as_deref(),
            Some("TachiPi-1.0.0-linux-arm64.deb")
        );
        assert_eq!(
            get("macos", "aarch64", false).as_deref(),
            Some("TachiPi-1.0.0-macos-arm64.dmg")
        );
        assert_eq!(
            get("macos", "x86_64", false).as_deref(),
            Some("TachiPi-1.0.0-macos-x64.dmg")
        );
        assert_eq!(get("windows", "aarch64", false), None);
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
