//! Managed Node sidecar hosting LNReader JS plugins (light novels).
//! Mirrors `server.rs` (Suwayomi): nothing is bundled in the installer — the
//! pinned Node runtime + this host's files are downloaded only when the user
//! clicks "Download and set up" in the app, then autostarted like Suwayomi.
//! Bound to 127.0.0.1:4568 with a per-install bearer token.
use anyhow::{anyhow, Result};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Pinned Node release (SHA-256 checked after download).
pub const NODE_VERSION: &str = "v22.14.0";
pub const PORT: u16 = 4568;

const HOST_SERVER: &str = include_str!("../../ln-host/server.js");
const HOST_PKG: &str = include_str!("../../ln-host/package.json");

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    NotInstalled,
    Installing { msg: String, frac: f32 },
    Stopped,
    Starting,
    Running,
    Failed(String),
}

pub struct LnServerManager {
    status: Arc<Mutex<Status>>,
    child: Arc<Mutex<Option<Child>>>,
    stop_requested: Arc<AtomicBool>,
    root: PathBuf,
}

fn set(status: &Arc<Mutex<Status>>, s: Status) {
    *status.lock().unwrap() = s;
}

/// (archive file name, pinned SHA-256) for this platform's Node build.
fn node_asset() -> Result<(&'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok(("node-v22.14.0-win-x64.zip", "55b639295920b219bb2acbcfa00f90393a2789095b7323f79475c9f34795f217")),
        ("linux", "x86_64") => Ok(("node-v22.14.0-linux-x64.tar.gz", "9d942932535988091034dc94cc5f42b6dc8784d6366df3a36c4c9ccb3996f0c2")),
        ("macos", "aarch64") => Ok(("node-v22.14.0-darwin-arm64.tar.gz", "e9404633bc02a5162c5c573b1e2490f5fb44648345d64a958b17e325729a5e42")),
        ("macos", "x86_64") => Ok(("node-v22.14.0-darwin-x64.tar.gz", "6698587713ab565a94a360e091df9f6d91c8fadda6d00f0cf6526e9b40bed250")),
        (o, a) => Err(anyhow!("there is no Node build for {o}/{a}; light-novel plugins are unavailable on this platform")),
    }
}

pub fn is_up(base: &str) -> bool {
    let Ok(c) = reqwest::blocking::Client::builder().timeout(Duration::from_secs(2)).build() else { return false };
    c.get(format!("{base}/health")).send().and_then(|r| r.text()).map(|t| t.contains("\"ok\":true")).unwrap_or(false)
}

fn sha256_hex(bytes: &[u8]) -> String {
    crate::sha256::hex(bytes)
}

impl LnServerManager {
    pub fn new() -> Self {
        let root = dirs::data_dir().unwrap_or_else(|| ".".into()).join("TachiPi");
        Self::with_root(root)
    }

    pub fn with_root(root: PathBuf) -> Self {
        let m = Self {
            status: Arc::new(Mutex::new(Status::NotInstalled)),
            child: Arc::new(Mutex::new(None)),
            stop_requested: Arc::new(AtomicBool::new(false)),
            root,
        };
        if m.installed() {
            *m.status.lock().unwrap() = Status::Stopped;
        }
        m
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{PORT}")
    }
    pub fn install_dir(&self) -> PathBuf {
        self.root.join("ln-host")
    }
    pub fn plugins_dir(&self) -> PathBuf {
        self.root.join("lnplugins")
    }
    pub fn log_path(&self) -> PathBuf {
        self.root.join("ln-host.log")
    }
    pub fn node_binary(&self) -> Option<PathBuf> {
        let name = if cfg!(windows) { "node.exe" } else { "node" };
        let direct = self.install_dir().join(name);
        if direct.exists() {
            return Some(direct);
        }
        let nested = self.install_dir().join("bin").join(name);
        if nested.exists() {
            return Some(nested);
        }
        if let Ok(rd) = fs::read_dir(self.install_dir()) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    if p.join(name).exists() {
                        return Some(p.join(name));
                    }
                    if p.join("bin").join(name).exists() {
                        return Some(p.join("bin").join(name));
                    }
                }
            }
        }
        None
    }
    pub fn installed(&self) -> bool {
        self.node_binary().is_some() && self.install_dir().join("host").join("server.js").exists()
    }
    pub fn token_file(&self) -> PathBuf {
        self.install_dir().join(".token")
    }
    /// Per-install bearer token (created on first install, kept across restarts).
    pub fn token(&self) -> String {
        let f = self.token_file();
        if let Ok(t) = fs::read_to_string(&f) {
            let t = t.trim().to_string();
            if !t.is_empty() {
                return t;
            }
        }
        let t = format!(
            "{:x}{:x}{:x}",
            crate::db::now(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0),
            std::process::id()
        );
        let _ = fs::create_dir_all(self.install_dir());
        let _ = fs::write(&f, &t);
        t
    }

    pub fn check(&self) {
        let mut slot = self.child.lock().unwrap();
        if let Some(c) = slot.as_mut() {
            if let Ok(Some(code)) = c.try_wait() {
                *slot = None;
                if *self.status.lock().unwrap() == Status::Running {
                    set(&self.status, Status::Failed(format!("The light-novel server stopped unexpectedly ({code}). See {}", self.log_path().display())));
                }
            }
        }
    }
}

impl LnServerManager {
    pub fn install(&self) {
        if matches!(self.status(), Status::Installing { .. } | Status::Starting | Status::Running) {
            return;
        }
        set(&self.status, Status::Installing { msg: "Preparing…".into(), frac: 0.0 });
        let (status, root) = (self.status.clone(), self.root.clone());
        std::thread::spawn(move || match do_install(&root, &status) {
            Ok(()) => set(&status, Status::Stopped),
            Err(e) => {
                let _ = fs::remove_dir_all(root.join("ln-host"));
                let _ = fs::remove_file(root.join("ln-download.part"));
                set(&status, Status::Failed(format!("Install failed: {e}")));
            }
        });
    }

    pub fn start(&self) {
        if matches!(self.status(), Status::Installing { .. } | Status::Starting | Status::Running) {
            return;
        }
        if !self.installed() {
            set(&self.status, Status::NotInstalled);
            return;
        }
        self.stop_requested.store(false, Ordering::SeqCst);
        set(&self.status, Status::Starting);
        let (status, child, stop) = (self.status.clone(), self.child.clone(), self.stop_requested.clone());
        let (install, plugins_dir, log) = (self.install_dir(), self.plugins_dir(), self.log_path());
        let token = self.token();
        let base = self.base_url();
        let node = self.node_binary();
        std::thread::spawn(move || {
            if is_up(&base) {
                set(&status, Status::Running);
                return;
            }
            let Some(node) = node else {
                set(&status, Status::Failed("Node runtime not found — reinstall the light-novel server.".into()));
                return;
            };
            match spawn_host(&node, &install, &plugins_dir, &log, &token) {
                Err(e) => set(&status, Status::Failed(format!("Could not start the light-novel server: {e}"))),
                Ok(c) => {
                    *child.lock().unwrap() = Some(c);
                    let started = Instant::now();
                    loop {
                        if stop.load(Ordering::SeqCst) {
                            return;
                        }
                        if is_up(&base) {
                            set(&status, Status::Running);
                            return;
                        }
                        if let Some(c) = child.lock().unwrap().as_mut() {
                            if let Ok(Some(code)) = c.try_wait() {
                                let tail = log_tail(&log);
                                set(&status, Status::Failed(format!("The light-novel server exited ({code}). {tail}")));
                                return;
                            }
                        }
                        if started.elapsed() > Duration::from_secs(60) {
                            set(&status, Status::Failed(format!("The light-novel server did not start. See {}", log.display())));
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(400));
                    }
                }
            }
        });
    }

    pub fn stop(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let s = if self.installed() { Status::Stopped } else { Status::NotInstalled };
        if !matches!(self.status(), Status::Installing { .. }) {
            set(&self.status, s);
        }
    }
}

fn log_tail(log: &Path) -> String {
    let t = fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = t.lines().rev().take(4).collect();
    format!("Log: {}", lines.into_iter().rev().collect::<Vec<_>>().join(" | "))
}

fn spawn_host(node: &Path, install: &Path, plugins_dir: &Path, log: &Path, token: &str) -> Result<Child> {
    fs::create_dir_all(plugins_dir)?;
    if let Some(p) = log.parent() {
        fs::create_dir_all(p)?;
    }
    let out = File::create(log)?;
    let err = out.try_clone()?;
    let host_dir = install.join("host");
    let mut cmd = Command::new(node);
    cmd.current_dir(&host_dir)
        .arg(host_dir.join("server.js"))
        .env("LN_HOST_PORT", PORT.to_string())
        .env("LN_HOST_TOKEN", token)
        .env("LN_PLUGINS_DIR", plugins_dir.to_string_lossy().to_string())
        .env("NODE_PATH", host_dir.join("node_modules").to_string_lossy().to_string());
    cmd.stdin(Stdio::null()).stdout(Stdio::from(out)).stderr(Stdio::from(err));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    Ok(cmd.spawn()?)
}


fn do_install(root: &Path, status: &Arc<Mutex<Status>>) -> Result<()> {
    let (asset, want_sha) = node_asset()?;
    let url = std::env::var("TACHIPI_LN_NODE_URL").unwrap_or_else(|_| format!("https://nodejs.org/dist/{NODE_VERSION}/{asset}"));
    fs::create_dir_all(root)?;
    let archive = root.join("ln-download.part");
    let tmp = root.join("ln-extract-tmp");
    let install = root.join("ln-host");
    let _ = fs::remove_dir_all(&tmp);
    let _ = fs::remove_dir_all(&install);

    let client = reqwest::blocking::Client::builder().connect_timeout(Duration::from_secs(30)).timeout(None).user_agent("TachiPi/0.1").build()?;
    let mut resp = client.get(&url).send()?.error_for_status()?;
    let total = resp.content_length().unwrap_or(0);
    let mut bytes: Vec<u8> = Vec::with_capacity(total as usize);
    {
        let mut buf = vec![0u8; 256 * 1024];
        let (mut done, mut last) = (0u64, Instant::now());
        loop {
            let n = resp.read(&mut buf)?;
            if n == 0 {
                break;
            }
            bytes.extend_from_slice(&buf[..n]);
            done += n as u64;
            if last.elapsed() > Duration::from_millis(250) {
                last = Instant::now();
                let frac = if total > 0 { done as f32 / total as f32 * 0.7 } else { 0.0 };
                set(status, Status::Installing { msg: format!("Downloading… {} / {} MB", done >> 20, total >> 20), frac });
            }
        }
        if total > 0 && done < total {
            return Err(anyhow!("download was cut short"));
        }
    }
    if sha256_hex(&bytes) != want_sha {
        return Err(anyhow!("downloaded Node archive failed its SHA-256 check — please try again"));
    }
    fs::write(&archive, &bytes)?;
    drop(bytes);

    fs::create_dir_all(&tmp)?;
    set(status, Status::Installing { msg: "Unpacking…".into(), frac: 0.7 });
    if asset.ends_with(".zip") {
        let mut ar = zip::ZipArchive::new(File::open(&archive)?)?;
        let n = ar.len();
        for i in 0..n {
            let mut f = ar.by_index(i)?;
            let Some(rel) = f.enclosed_name() else { continue };
            let out = tmp.join(rel);
            if f.is_dir() {
                fs::create_dir_all(&out)?;
            } else {
                if let Some(p) = out.parent() {
                    fs::create_dir_all(p)?;
                }
                std::io::copy(&mut f, &mut File::create(&out)?)?;
                #[cfg(unix)]
                if let Some(m) = f.unix_mode() {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&out, fs::Permissions::from_mode(m));
                }
            }
            if i % 100 == 0 {
                set(status, Status::Installing { msg: "Unpacking…".into(), frac: 0.7 + 0.2 * (i as f32 / n as f32) });
            }
        }
    } else {
        let f = File::open(&archive)?;
        let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(f));
        ar.set_preserve_permissions(true);
        ar.unpack(&tmp)?;
        #[cfg(unix)]
        chmod_tree(&tmp)?;
    }
    finish_install(&tmp, &archive, &install, status)
}


fn finish_install(tmp: &Path, archive: &Path, install: &Path, status: &Arc<Mutex<Status>>) -> Result<()> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(tmp)?.flatten().map(|e| e.path()).collect();
    let top = if dirs.len() == 1 && dirs[0].is_dir() { dirs.remove(0) } else { tmp.to_path_buf() };
    fs::create_dir_all(install)?;
    let node_name = if cfg!(windows) { "node.exe" } else { "node" };
    for name in [node_name, "node"] {
        let src = top.join(name);
        if src.exists() {
            let _ = fs::rename(&src, install.join(name));
        }
    }
    for name in ["bin", "lib", "include", "share"] {
        if top.join(name).exists() {
            let _ = fs::rename(top.join(name), install.join(name));
        }
    }
    let _ = fs::remove_dir_all(tmp);
    let _ = fs::remove_file(archive);

    let host = install.join("host");
    fs::create_dir_all(&host)?;
    fs::write(host.join("server.js"), HOST_SERVER)?;
    fs::write(host.join("package.json"), HOST_PKG)?;
    set(status, Status::Installing { msg: "Installing light-novel host…".into(), frac: 0.9 });
    let npm_unix = install.join("lib").join("node_modules").join("npm").join("bin").join("npm-cli.js");
    let npm_win = install.join("node_modules").join("npm").join("bin").join("npm-cli.js");
    let npm = if npm_unix.exists() { npm_unix } else { npm_win };
    let node = install.join(node_name);
    let node = if node.exists() { node } else { install.join("bin").join(node_name) };
    if npm.exists() && node.exists() {
        let out = Command::new(&node).arg(&npm).arg("install").arg("--omit=dev").arg("--no-audit").arg("--no-fund").current_dir(&host).stdout(Stdio::null()).stderr(Stdio::piped()).output();
        match out {
            Ok(o) if o.status.success() => {}
            Ok(o) => return Err(anyhow!("npm install failed: {}", String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or("unknown error"))),
            Err(e) => return Err(anyhow!("could not run npm: {e}")),
        }
    }
    set(status, Status::Installing { msg: "Installing light-novel host…".into(), frac: 1.0 });
    if !node.exists() {
        return Err(anyhow!("the downloaded Node package has an unexpected layout"));
    }
    Ok(())
}

#[cfg(unix)]
fn chmod_tree(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for e in fs::read_dir(dir)?.flatten() {
        let p = e.path();
        if p.is_dir() {
            chmod_tree(&p)?;
        } else {
            let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o755));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_pins_are_wellformed() {
        let (name, sha) = node_asset().unwrap();
        assert!(name.starts_with("node-v22.14.0-"));
        assert_eq!(sha.len(), 64);
    }
}


