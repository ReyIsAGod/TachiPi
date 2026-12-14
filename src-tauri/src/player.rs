//! Anime playback via a pinned mpv build downloaded ONLY through the
//! in-app Install button (like Suwayomi/Syncthing — nothing bundled).
//! Every supported platform downloads the same way: Windows the official
//! x86_64 CI zip, macOS the official arm/intel CI zip, and Linux the pinned
//! anylinux AppImage (mpv ships no upstream Linux binary). A system mpv on
//! PATH is always accepted as a fallback, so package-manager users keep
//! working. Windows embeds via `--wid` child HWND and Linux via `--wid`
//! child X11 window (the app forces GTK's X11 backend when XWayland is
//! available, so this also works inside Wayland sessions); macOS runs mpv
//! as a borderless always-on-top window positioned over the player stage
//! (the standalone mpv cocoa VO has no embedding API), as does Linux when
//! no X11 display exists at all.
//! Drive mpv with JSON IPC over a named pipe (Windows) / unix socket; emit
//! `player-changed` events to the frontend.
use anyhow::{anyhow, Result};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Pinned mpv (official first-party CI build, `git-release` tag rolling).
#[allow(dead_code)]
pub const MPV_VERSION: &str = "v0.42.0-dev-g97f1d5071-47133079861";
const MPV_SHA_WIN64: &str = "14db374263824eb7dd3a3e475750d70cb715f7b91c1f9005a882b6246fae3305";
/// Pinned macOS mpv builds (same official `git-release` rolling tag; the
/// macOS 15 variants run on every supported macOS, unlike the 26/27 builds).
const MPV_SHA_MACOS_ARM: &str = "3173d657848a5039bb4f5e7f9370fbfbfe99063fdce5119e8005375b769c4165";
const MPV_SHA_MACOS_INTEL: &str = "15e8dd668ee9a07edfd59b17a4897553c2e473b0eb9bb85940043b31dcbbcebd";
/// Pinned Linux mpv AppImage (`pkgforge-dev/mpv-AppImage`, built by
/// quick-sharun). The upstream mpv project publishes no Linux executable,
/// so this is the portable build the in-app Install button downloads. The
/// AppImage uses uruntime, which runs without FUSE (it extracts itself when
/// FUSE/window mounting is unavailable), so it works on minimal desktops.
const MPV_LINUX_TAG: &str = "v0.42.0@2026-12-11_1797008334";
const MPV_LINUX_ASSET_X64: &str = "mpv-v0.42.0-anylinux-x86_64.AppImage";
const MPV_LINUX_ASSET_ARM64: &str = "mpv-v0.42.0-anylinux-aarch64.AppImage";
const MPV_SHA_LINUX_X64: &str = "837b501955a2717e58cdf1575b2e488badd0935f35abcfd98607d6b33df0cf36";
const MPV_SHA_LINUX_ARM64: &str = "8092eab51eac974ca9adf3754123e746f113521780021e02163037da6dd8b1dd";
/// Pinned ffmpeg (BtbN `latest` tag build; rolling â€” SHA verified at install).
pub const FFMPEG_SHA_WIN64: &str = "57a5e49acc6388a2316baeef5ff964c9145e917c71cdc652802b2dec0038f5f0";
pub const FFMPEG_ASSET_WIN64: &str = "ffmpeg-master-latest-win64-gpl.zip";
/// Pinned Linux ffmpeg (same BtbN `latest` builds as Windows, .tar.xz).
const FFMPEG_SHA_LINUX64: &str = "14aaf1af7309e7bd7bef6147c626941d981077507f9e3b2fc92a79ba83ffe8d2";
const FFMPEG_ASSET_LINUX64: &str = "ffmpeg-master-latest-linux64-gpl.tar.xz";
const FFMPEG_SHA_LINUX_ARM64: &str = "aee77d2ebb397f2f0d6ef482cb7c282170140c29e64f71467292c2ede326b1ae";
const FFMPEG_ASSET_LINUX_ARM64: &str = "ffmpeg-master-latest-linuxarm64-gpl.tar.xz";
/// Pinned macOS ffmpeg (eugeneware/ffmpeg-static versioned release; BtbN
/// ships no macOS build). The .gz assets decompress to a bare Mach-O.
const FFMPEG_MACOS_TAG: &str = "b6.1.1";
const FFMPEG_SHA_MACOS_ARM: &str = "8923876afa8db5585022d7860ec7e589af192f441c56793971276d450ed3bbfa";
const FFMPEG_SHA_MACOS_INTEL: &str = "929b375c1182d956c51f7ac25e0b2b0411fb01f6f407aa15c9758efeb4242106";

/// How a pinned ffmpeg package must be unpacked.
#[derive(Clone, Copy, PartialEq, Debug)]
enum FfmpegKind {
    Zip,
    TarXz,
    GzBinary,
}

/// (download URL, pinned SHA-256, kind) for an OS/arch pair, mirroring
/// `mpv_asset_for`: the in-app Install button downloads mpv + ffmpeg on
/// every supported platform. Pure so the table is testable anywhere.
fn ffmpeg_asset_for(os: &str, arch: &str) -> Option<(String, &'static str, FfmpegKind)> {
    let btbn = |asset: &str| format!("https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/{asset}");
    match (os, arch) {
        ("windows", "x86_64") => Some((btbn(FFMPEG_ASSET_WIN64), FFMPEG_SHA_WIN64, FfmpegKind::Zip)),
        ("linux", "x86_64") => Some((btbn(FFMPEG_ASSET_LINUX64), FFMPEG_SHA_LINUX64, FfmpegKind::TarXz)),
        ("linux", "aarch64") => Some((btbn(FFMPEG_ASSET_LINUX_ARM64), FFMPEG_SHA_LINUX_ARM64, FfmpegKind::TarXz)),
        ("macos", "aarch64") => Some((
            format!("https://github.com/eugeneware/ffmpeg-static/releases/download/{FFMPEG_MACOS_TAG}/ffmpeg-darwin-arm64.gz"),
            FFMPEG_SHA_MACOS_ARM,
            FfmpegKind::GzBinary,
        )),
        ("macos", "x86_64") => Some((
            format!("https://github.com/eugeneware/ffmpeg-static/releases/download/{FFMPEG_MACOS_TAG}/ffmpeg-darwin-x64.gz"),
            FFMPEG_SHA_MACOS_INTEL,
            FfmpegKind::GzBinary,
        )),
        _ => None,
    }
}

/// Package kind from a (dev-override) URL's suffix, query ignored.
fn ffmpeg_kind_for_url(url: &str) -> FfmpegKind {
    let path = url.split(['?', '#']).next().unwrap_or(url).to_lowercase();
    if path.ends_with(".tar.xz") {
        FfmpegKind::TarXz
    } else if path.ends_with(".gz") {
        FfmpegKind::GzBinary
    } else {
        FfmpegKind::Zip
    }
}
// NOTE: uosc (the in-mpv proximity UI) was removed in round 13 â€” it
// showed on pause but its mouse zones never received input over the
// embedded child HWND, and it kept popping up as a nuisance in both
// windowed and fullscreen. The app's own HTML chrome (windowed bar +
// fullscreen bar) is now the only player UI; mpv is spawned --no-config
// with --osc=no so no in-mpv UI can appear at all.
//
// Thumbfast (po5/thumbfast, Todo.md) is loaded explicitly via --script
// alongside tachipi-bridge.lua (clicks + header forwarding + thumbnail
// relay). Thumbfast spawns its own thumbnailer mpv subprocess; the
// bridge forwards the stream's HTTP headers to it so header-gated CDNs
// still produce previews. The HTML seekbar hover asks for a thumbnail
// over IPC and renders the returned PNG â€” no in-mpv UI is involved.

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    NotInstalled,
    Installing { msg: String, frac: f32 },
    Ready,
    Failed(String),
}

fn set(s: &Arc<Mutex<Status>>, v: Status) {
    *s.lock().unwrap() = v;
}

pub struct PlayerManager {
    pub status: Arc<Mutex<Status>>,
    child: Arc<Mutex<Option<Child>>>,
    root: PathBuf,
    ipc_name: Arc<Mutex<String>>,
    /// Standalone-window fullscreen state (macOS/Linux + the Windows
    /// fallback): `toggle_fullscreen` flips it on success so the frontend
    /// label can track mpv's own window fullscreen. Windows embedded
    /// playback never uses it (the Tauri window fullscreens instead).
    standalone_fs: Arc<AtomicBool>,
    stop_requested: Arc<AtomicBool>,
    /// Embedded-video child HWND (as isize; 0 = none). Windows only.
    video_hwnd: Arc<Mutex<isize>>,
    /// Last physical bounds (parent client coords) passed to
    /// `layout_video_host`. Window regions are in window-local coords,
    /// so the popup cutout must be recomputed against these whenever
    /// the host moves/resizes.
    last_bounds: Arc<Mutex<(i32, i32, i32, i32)>>,
    /// Popup cutout rect (parent client coords, physical px) clipped out
    /// of the embedded video windows' regions while a Thumbfast preview
    /// / player-settings popup is open, so the HTML popup paints over
    /// playback (its CSS z-index is above the video) without the video
    /// window moving or resizing. None = no cutout.
    overlay_cutout: Arc<Mutex<Option<(i32, i32, i32, i32)>>>,
    /// IPC write lock (no persistent connection held here anymore).
    ///
    /// DESIGN (proven by probe against the real mpv binary, Todo round 7):
    /// mpv's IPC pipe is single-instance and its per-client thread services
    /// a connection reliably only until the first pause; after that, writes
    /// on the long-lived duplex connection block forever (pipe buffer full,
    /// mpv stopped reading that client) â€” pause permanently wedged every
    /// control, and unpausing was impossible. A FRESH short-lived
    /// connection per command works instantly even after pause (17 ms
    /// reply). So: the observer keeps one long-lived connection purely for
    /// draining property events, and EVERY command (`command()`) opens a
    /// fresh duplex connection, writes, reads the reply, closes. Replies
    /// are per-connection in mpv, which is exactly why the fresh
    /// connection must read its own reply â€” and it does.
    ipc_writer: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    /// Playback session counter, bumped on every open/stop. Observers from
    /// a previous episode must not emit (or save progress) once a new
    /// episode has started — their events would seek/progress the wrong video.
    session: Arc<std::sync::atomic::AtomicU64>,
    /// Last standalone bounds (screen physical px, macOS/Linux) reported by
    /// the frontend. Kept so an HTML popup can hide the video window and
    /// restore it to exactly the same place afterwards.
    last_standalone: Arc<Mutex<Option<(i32, i32, i32, i32)>>>,
    /// macOS/Linux: an HTML popup (player settings) is open over the video
    /// area. The standalone mpv window is minimized while this is set, and
    /// `layout_standalone` keeps remembering bounds without re-showing it.
    popup_hidden: Arc<AtomicBool>,
}

impl PlayerManager {
    pub fn new() -> Self {
        let root = dirs::data_dir().unwrap_or_else(|| ".".into()).join("TachiPi");
        Self::with_root(root)
    }
    pub fn with_root(root: PathBuf) -> Self {
        let m = Self {
            status: Arc::new(Mutex::new(Status::NotInstalled)),
            child: Arc::new(Mutex::new(None)),
            root,
            ipc_name: Arc::new(Mutex::new(String::new())),
            standalone_fs: Arc::new(AtomicBool::new(false)),
            stop_requested: Arc::new(AtomicBool::new(false)),
            video_hwnd: Arc::new(Mutex::new(0)),
            last_bounds: Arc::new(Mutex::new((0, 0, 0, 0))),
            overlay_cutout: Arc::new(Mutex::new(None)),
            ipc_writer: Arc::new(Mutex::new(None)),
            session: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            last_standalone: Arc::new(Mutex::new(None)),
            popup_hidden: Arc::new(AtomicBool::new(false)),
        };
        if m.installed() {
            *m.status.lock().unwrap() = Status::Ready;
        }
        m
    }
    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }
    pub fn install_dir(&self) -> PathBuf {
        self.root.join("player")
    }
    pub fn log_path(&self) -> PathBuf {
        self.root.join("player.log")
    }
    pub fn mpv_binary(&self) -> Option<PathBuf> {
        self.managed_mpv_binary().or_else(system_mpv_binary)
    }

    /// mpv inside the managed player dir (the pinned download from the
    /// in-app Install button). The macOS bundle keeps its Contents layout
    /// so its Info.plist/icon survive (see `stage_macos_mpv_bundle`).
    pub fn managed_mpv_binary(&self) -> Option<PathBuf> {
        let name = if cfg!(windows) { "mpv.exe" } else { "mpv" };
        let d = self.install_dir();
        #[allow(unused_mut)]
        let mut cands = vec![d.join(name), d.join("mpv").join(name)];
        #[cfg(target_os = "macos")]
        cands.push(d.join("mpv.app").join("Contents").join("MacOS").join(name));
        // Linux: the pinned download is an AppImage kept under its own name.
        #[cfg(target_os = "linux")]
        {
            cands.insert(0, d.join("mpv.AppImage"));
            // Extracted-appimage layout (in case a future build unpacks it).
            cands.push(d.join("mpv-app").join("AppRun"));
            cands.push(d.join("squashfs-root").join("AppRun"));
        }
        for cand in cands {
            if cand.exists() {
                return Some(cand);
            }
        }
        if let Ok(rd) = fs::read_dir(&d) {
            for e in rd.flatten() {
                let p = e.path().join(name);
                if p.exists() {
                    return Some(p);
                }
            }
        }
        None
    }
    /// Remove any leftover uosc bundle from older player installs
    /// (`<player>/portable_config/scripts/uosc`). Called on spawn (and
    /// the dir is never passed as --config-dir anymore), so a pre-round-13
    /// install cleans itself up on first playback.
    fn remove_stale_uosc(&self) {
        let d = self.install_dir().join("portable_config").join("scripts").join("uosc");
        if d.exists() {
            let _ = fs::remove_dir_all(&d);
        }
    }

    /// `<root>/player/scripts/` â€” where the bundled Thumbfast + bridge
    /// scripts live (written at player install, refreshed from the
    /// embedded copies at spawn when stale).
    pub fn scripts_dir(&self) -> PathBuf {
        self.install_dir().join("scripts")
    }

    /// Ensure the Thumbfast + bridge scripts exist in the player dir,
    /// refreshed from the embedded copies when their content differs.
    /// Returns the script paths to pass as `--script=` (empty when the
    /// embedded copies are unavailable â€” playback then runs scriptless,
    /// exactly as before).
    pub fn ensure_scripts(&self) -> Vec<PathBuf> {
        const THUMBFAST_LUA: &str = include_str!("../resources/thumbfast.lua");
        const BRIDGE_LUA: &str = include_str!("../resources/tachipi-bridge.lua");
        let dir = self.scripts_dir();
        let _ = fs::create_dir_all(&dir);
        let mut ok = true;
        for (name, body) in [("thumbfast.lua", THUMBFAST_LUA), ("tachipi-bridge.lua", BRIDGE_LUA)] {
            let dest = dir.join(name);
            let stale = fs::read_to_string(&dest).map(|s| s != body).unwrap_or(true);
            if stale && fs::write(&dest, body).is_err() {
                ok = false;
            }
        }
        if ok {
            vec![dir.join("thumbfast.lua"), dir.join("tachipi-bridge.lua")]
        } else {
            vec![]
        }
    }

    pub fn ffmpeg_binary(&self) -> Option<PathBuf> {
        self.managed_ffmpeg_binary().or_else(system_ffmpeg_binary)
    }

    /// ffmpeg inside the managed player dir (the pinned download every
    /// platform's Install button fetches; see `ffmpeg_asset_for`).
    pub fn managed_ffmpeg_binary(&self) -> Option<PathBuf> {
        let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
        let d = self.install_dir();
        for cand in [d.join(name), d.join("ffmpeg").join("bin").join(name), d.join("bin").join(name)] {
            if cand.exists() {
                return Some(cand);
            }
        }
        if let Ok(rd) = fs::read_dir(&d) {
            for e in rd.flatten() {
                for cand in [e.path().join("bin").join(name), e.path().join(name)] {
                    if cand.exists() {
                        return Some(cand);
                    }
                }
            }
        }
        None
    }
    pub fn installed(&self) -> bool {
        self.mpv_binary().is_some()
    }

    pub fn install(&self) {
        if matches!(self.status(), Status::Installing { .. }) {
            return;
        }
        set(&self.status, Status::Installing { msg: "Preparingâ€¦".into(), frac: 0.0 });
        let (status, root) = (self.status.clone(), self.root.clone());
        std::thread::spawn(move || match do_install(&root, &status) {
            Ok(()) => set(&status, Status::Ready),
            Err(e) => {
                let _ = fs::remove_dir_all(root.join("player"));
                set(&status, Status::Failed(format!("Install failed: {e}")));
            }
        });
    }

    /// Kill the mpv child only. The embedded host window SURVIVES so the
    /// next `open()` (episode switch) reuses it â€” `open()` calls this first,
    /// and destroying the host there raced the caller-side UI-thread
    /// creation that feeds `--wid` (mpv then found a dead HWND and opened
    /// its own window).
    fn stop_child(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
        self.session.fetch_add(1, Ordering::SeqCst);
        // Drop the persistent IPC writer first: it holds the pipe open, and
        // shutting it down promptly unblocks the observer read loop.
        *self.ipc_writer.lock().unwrap() = None;
        // Clear the pipe name too: a stale name made the next command()
        // open a dead pipe ("player IPC connect failed: â€¦ os error 2")
        // instead of reporting "player is not running".
        let old_ipc = std::mem::take(&mut *self.ipc_name.lock().unwrap());
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        // Unix: mpv does not always unlink its listening socket on kill -
        // remove the per-spawn path so stale sockets do not pile up in the
        // runtime/temp dir. Windows named pipes disappear with the process.
        #[cfg(unix)]
        if !old_ipc.is_empty() {
            let _ = fs::remove_file(&old_ipc);
        }
        #[cfg(not(unix))]
        let _ = old_ipc;
        self.popup_hidden.store(false, Ordering::SeqCst);
        // NOTE: last_standalone is deliberately kept across stop_child (the
        // episode-switch path): open() reuses it as the standalone window's
        // initial geometry so switching episodes doesn't flash a
        // default-sized window at the wrong place. stop_process clears it.
    }

    /// Current playback session (see `session` field). Observers capture it
    /// at spawn and go silent once it changes.
    pub fn session(&self) -> u64 {
        self.session.load(Ordering::SeqCst)
    }

    pub fn stop_process(&self) {
        self.stop_child();
        *self.last_standalone.lock().unwrap() = None;
        self.destroy_video_host();
    }

    /// Create (once) the child HWND mpv renders into, parented to the main
    /// window. Must be called on the UI thread; returns the HWND, or 0 when
    /// hosting is unavailable (mpv then opens its own window).
    #[cfg(windows)]
    pub fn ensure_video_host(&self, parent_hwnd: isize) -> isize {
        ensure_video_host_impl(self, parent_hwnd)
    }
    #[cfg(target_os = "linux")]
    pub fn ensure_video_host(&self, parent_hwnd: isize) -> isize {
        ensure_video_host_impl(self, parent_hwnd)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    pub fn ensure_video_host(&self, _parent_hwnd: isize) -> isize {
        0
    }

    /// Current embedded-video host HWND (0 = none). Read-only: unlike
    /// `ensure_video_host`, this never creates a window â€” `open()` calls it
    /// from a blocking-pool thread, and a window created there belongs to a
    /// thread with no message loop, so mpv renders to a surface that never
    /// paints (the "mpv opens its own window" bug). Creation happens on the
    /// UI thread via `ensure_video_host` before `open()` is called.
    pub fn video_host(&self) -> isize {
        *self.video_hwnd.lock().unwrap()
    }

    /// Move/resize the embedded video window to `bounds` (client coords of
    /// the main window). No-op when no host exists (standalone mpv).
    pub fn layout_video_host(&self, parent_hwnd: isize, bounds: (i32, i32, i32, i32)) {
        *self.last_bounds.lock().unwrap() = bounds;
        #[cfg(windows)]
        layout_video_host_impl(&self.video_hwnd, parent_hwnd, bounds);
        #[cfg(target_os = "linux")]
        x11_layout_video_host(&self.video_hwnd, bounds);
        #[cfg(not(any(windows, target_os = "linux")))]
        let _ = (parent_hwnd, bounds);
        // A resize/move invalidates the popup cutout's host-local coords:
        // re-apply against the new bounds (window regions are local).
        self.apply_overlay_cutout(parent_hwnd);
    }

    /// Move/resize the standalone mpv window (macOS/Linux) over the player
    /// stage. `bounds` are SCREEN physical px (the caller converts from
    /// window-local CSS px, with the macOS bottom-left origin flip); `None`
    /// hides the window while the reader is not showing the player.
    /// Uses mpv's runtime `geometry` property, which applies position and
    /// size during playback (see mpv's `--geometry` docs). Windows embeds
    /// mpv instead, so the method is unreferenced there.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn layout_standalone(&self, bounds: Option<(i32, i32, i32, i32)>) -> Result<()> {
        // Always remember the latest real rect, even while a popup has the
        // window hidden: that is where it must reappear.
        if let Some(b) = bounds {
            if b.2 > 0 && b.3 > 0 {
                *self.last_standalone.lock().unwrap() = Some(b);
            }
        }
        if self.popup_hidden.load(Ordering::SeqCst) || self.ipc_name().is_empty() {
            return Ok(());
        }
        match bounds {
            Some((x, y, w, h)) if w > 0 && h > 0 => {
                // Un-minimise first: a hidden player must reappear before it
                // is moved (minimized windows ignore geometry on some OSes).
                let _ = self.command(&[
                    serde_json::json!("set_property"),
                    serde_json::json!("window-minimized"),
                    serde_json::json!(false),
                ]);
                // mpv's geometry cannot express negative absolute positions
                // (a negative x/y means "from the right/bottom edge"), so on
                // a monitor left of/above the primary one fall back to a
                // size-only update and let the compositor place it.
                let geo = if x >= 0 && y >= 0 {
                    format!("{w}x{h}+{x}+{y}")
                } else {
                    format!("{w}x{h}")
                };
                self.command(&[
                    serde_json::json!("set_property"),
                    serde_json::json!("geometry"),
                    serde_json::json!(geo),
                ])
            }
            _ => {
                // Best-effort: some VOs/Wayland sessions cannot minimise;
                // the reader also stops playback on Back.
                let _ = self.command(&[
                    serde_json::json!("set_property"),
                    serde_json::json!("window-minimized"),
                    serde_json::json!(true),
                ]);
                Ok(())
            }
        }
    }

    /// macOS/Linux: hide/restore the standalone player window around an HTML
    /// popup that must paint over the video area (the player-settings
    /// popover). A separate top-level window cannot be clipped per-region on
    /// macOS or Wayland, so the only portable option is to minimize it and
    /// bring it back to the last rect the frontend reported. On Windows the
    /// embedded child HWND is clipped instead (see `set_overlay_cutout`).
    #[cfg_attr(windows, allow(dead_code))]
    pub fn set_popup_hidden(&self, hidden: bool) {
        let was = self.popup_hidden.swap(hidden, Ordering::SeqCst);
        if hidden == was || self.ipc_name().is_empty() {
            return;
        }
        if hidden {
            let _ = self.command(&[
                serde_json::json!("set_property"),
                serde_json::json!("window-minimized"),
                serde_json::json!(true),
            ]);
            return;
        }
        match *self.last_standalone.lock().unwrap() {
            Some(b) => {
                let _ = self.layout_standalone(Some(b));
            }
            // No layout reported yet: still un-minimize so opening/closing
            // the popover very early cannot leave the video hidden.
            None => {
                let _ = self.command(&[
                    serde_json::json!("set_property"),
                    serde_json::json!("window-minimized"),
                    serde_json::json!(false),
                ]);
            }
        }
    }

    /// Clip a popup-shaped hole out of the embedded video windows'
    /// regions (parent client coords, physical px) so the HTML popup
    /// paints over playback at that spot — playback itself never moves
    /// or resizes. `None` restores the full video surface.
    #[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
    pub fn set_overlay_cutout(&self, parent_hwnd: isize, rect: Option<(i32, i32, i32, i32)>) {
        *self.overlay_cutout.lock().unwrap() = rect;
        self.apply_overlay_cutout(parent_hwnd);
    }

    fn apply_overlay_cutout(&self, _parent_hwnd: isize) {
        #[cfg(windows)]
        apply_overlay_cutout_impl(&self.video_hwnd, &self.last_bounds, &self.overlay_cutout);
        #[cfg(target_os = "linux")]
        x11_apply_overlay_cutout(&self.video_hwnd, &self.last_bounds, &self.overlay_cutout);
    }

    fn destroy_video_host(&self) {
        *self.overlay_cutout.lock().unwrap() = None;
        *self.last_bounds.lock().unwrap() = (0, 0, 0, 0);
        #[cfg(windows)]
        destroy_video_host_impl(&self.video_hwnd);
        #[cfg(target_os = "linux")]
        x11_destroy_video_host(&self.video_hwnd);
    }

    pub fn ipc_name(&self) -> String {
        self.ipc_name.lock().unwrap().clone()
    }
    fn set_ipc(&self, v: String) {
        *self.ipc_name.lock().unwrap() = v;
    }
}

/// Pinned mpv asset for an OS/arch pair (filename, SHA-256). Pure so every
/// platform branch can be unit-tested from any host.
fn mpv_asset_for(os: &str, arch: &str) -> Result<(&'static str, &'static str)> {
    match (os, arch) {
        ("windows", "x86_64") => Ok((
            "mpv-v0.42.0-dev-g97f1d5071-47133079861-x86_64-pc-windows-msvc.zip",
            MPV_SHA_WIN64,
        )),
        ("macos", "aarch64") => Ok((
            "mpv-v0.42.0-dev-g97f1d5071-47133079861-macos-15-arm.zip",
            MPV_SHA_MACOS_ARM,
        )),
        ("macos", "x86_64") => Ok((
            "mpv-v0.42.0-dev-g97f1d5071-47133079861-macos-15-intel.zip",
            MPV_SHA_MACOS_INTEL,
        )),
        ("linux", "x86_64") => Ok((MPV_LINUX_ASSET_X64, MPV_SHA_LINUX_X64)),
        ("linux", "aarch64") => Ok((MPV_LINUX_ASSET_ARM64, MPV_SHA_LINUX_ARM64)),
        (o, a) => Err(anyhow!(
            "there is no pinned mpv build for {o}/{a}; install mpv with your package manager or set TACHIPI_MPV_BINARY"
        )),
    }
}

fn mpv_asset() -> Result<(&'static str, &'static str)> {
    mpv_asset_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// Download URL for a pinned mpv asset. Windows/macOS use mpv's official
/// `git-release` CI assets; Linux uses the pinned anylinux AppImage release
/// (uruntime, so no FUSE needed). `TACHIPI_MPV_URL` overrides both.
fn mpv_download_url_for(os: &str, file: &str) -> String {
    match os {
        "linux" => format!(
            "https://github.com/pkgforge-dev/mpv-AppImage/releases/download/{MPV_LINUX_TAG}/{file}"
        ),
        _ => format!("https://github.com/mpv-player/mpv/releases/download/git-release/{file}"),
    }
}

/// Does this OS/arch triplet have a pinned downloadable mpv? Mirrors
/// `mpv_asset_for`; used by the UI to decide whether to show Install.
pub fn has_pinned_mpv(os: &str, arch: &str) -> bool {
    mpv_asset_for(os, arch).is_ok()
}

/// Locate an executable by name on PATH (plus the usual install prefixes a
/// GUI launch may miss when PATH is minimal). Pure over its inputs so it
/// can be unit-tested with fake dirs. Only the macOS/Linux lookups use it.
#[cfg_attr(windows, allow(dead_code))]
fn find_on_path(name: &str, path_var: &str, extra_dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in std::env::split_paths(path_var) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    for dir in extra_dirs {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// System mpv from PATH — accepted on macOS/Linux when the user already has
/// one (or as a fallback when the pinned download is unavailable). Never on
/// Windows: there the pinned download is the only supported mpv.
fn system_mpv_binary() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        None
    }
    #[cfg(not(windows))]
    {
        let name = "mpv";
        // TACHIPI_MPV_BINARY wins (explicit user override).
        if let Ok(p) = std::env::var("TACHIPI_MPV_BINARY") {
            let p = PathBuf::from(p);
            if p.is_file() {
                return Some(p);
            }
        }
        match std::env::consts::OS {
            "linux" => find_on_path(
                name,
                &std::env::var("PATH").unwrap_or_default(),
                &[PathBuf::from("/usr/bin"), PathBuf::from("/usr/local/bin")],
            ),
            "macos" => {
                // Homebrew (Apple silicon + Intel) and the official .app.
                let mut extra = vec![
                    PathBuf::from("/opt/homebrew/bin"),
                    PathBuf::from("/usr/local/bin"),
                    PathBuf::from("/Applications/mpv.app/Contents/MacOS"),
                ];
                if let Some(home) = dirs::home_dir() {
                    extra.push(home.join("Applications").join("mpv.app").join("Contents").join("MacOS"));
                }
                find_on_path(name, &std::env::var("PATH").unwrap_or_default(), &extra)
            }
            _ => None,
        }
    }
}

/// System ffmpeg from PATH — fallback on every platform when no managed
/// (pinned-download) ffmpeg is installed yet, plus the explicit
/// TACHIPI_FFMPEG_BINARY override. The managed download is preferred
/// everywhere (see `ffmpeg_binary`); this only changes precedence, and
/// Windows now honors it too instead of reporting ffmpeg missing when a
/// system copy exists but the bundle was never installed.
fn system_ffmpeg_binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("TACHIPI_FFMPEG_BINARY") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    {
        match std::env::consts::OS {
            "windows" => find_on_path(name, &std::env::var("PATH").unwrap_or_default(), &[]),
            "linux" => find_on_path(
                name,
                &std::env::var("PATH").unwrap_or_default(),
                &[PathBuf::from("/usr/bin"), PathBuf::from("/usr/local/bin")],
            ),
            "macos" => {
                let mut extra = vec![PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")];
                if let Some(home) = dirs::home_dir() {
                    extra.push(home.join(".local").join("bin"));
                }
                find_on_path(name, &std::env::var("PATH").unwrap_or_default(), &extra)
            }
            _ => None,
        }
    }
}

/// One-line install hint for a missing system binary, phrased for the
/// common package managers (used in error messages + Settings copy).
pub fn system_binary_hint(os: &str, name: &str) -> String {
    match os {
        "linux" => format!("install it with your package manager, e.g. `sudo apt install {name}` (Debian/Ubuntu), `sudo dnf install {name}` (Fedora) or `sudo pacman -S {name}` (Arch)"),
        "macos" => format!("install it with Homebrew: `brew install {name}`"),
        _ => format!("install {name} and make sure it is on your PATH"),
    }
}

/// Human hint for where the player binaries came from (Settings copy).
pub fn player_source_hint() -> &'static str {
    match std::env::consts::OS {
        "windows" => "pinned mpv + ffmpeg, downloaded in-app",
        "macos" => "pinned mpv + ffmpeg, downloaded in-app",
        "linux" => "pinned mpv (AppImage) + ffmpeg, downloaded in-app",
        _ => "system mpv + ffmpeg from your PATH",
    }
}

fn download(url: &str, dest: &Path, status: &Arc<Mutex<Status>>, lo: f32, hi: f32) -> Result<()> {
    let client = reqwest::blocking::Client::builder().connect_timeout(Duration::from_secs(30)).timeout(None).user_agent("TachiPi/0.1").build()?;
    let mut resp = client.get(url).send()?.error_for_status()?;
    let total = resp.content_length().unwrap_or(0);
    let mut f = File::create(dest)?;
    let mut buf = vec![0u8; 256 * 1024];
    let (mut done, mut last) = (0u64, Instant::now());
    loop {
        let n = resp.read(&mut buf)?;
        if n == 0 {
            break;
        }
        f.write_all(&buf[..n])?;
        done += n as u64;
        if last.elapsed() > Duration::from_millis(250) {
            last = Instant::now();
            let frac = if total > 0 { lo + (hi - lo) * (done as f32 / total as f32) } else { lo };
            set(status, Status::Installing { msg: format!("Downloadingâ€¦ {} / {} MB", done >> 20, total >> 20), frac });
        }
    }
    if total > 0 && done < total {
        return Err(anyhow!("download was cut short"));
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path)?;
    Ok(crate::sha256::hex(&bytes))
}

fn unpack_zip(archive: &Path, tmp: &Path) -> Result<()> {
    fs::create_dir_all(tmp)?;
    let mut ar = zip::ZipArchive::new(File::open(archive)?)?;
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
        }
        let _ = n;
    }
    Ok(())
}

fn do_install(root: &Path, status: &Arc<Mutex<Status>>) -> Result<()> {
    fs::create_dir_all(root)?;
    let install = root.join("player");
    let tmp = root.join("player-tmp");
    // Platforms without a pinned asset (e.g. an unusual Linux arch) can
    // still install if the user has a system mpv: stage the scripts and
    // report Ready, exactly like a managed install.
    let (mpv_file, mpv_sha) = match mpv_asset() {
        Ok(a) => a,
        Err(e) => {
            if system_mpv_binary().is_some() {
                fs::create_dir_all(install.join("scripts"))?;
                stage_player_scripts(&install);
                set(status, Status::Installing { msg: "Almost done…".into(), frac: 1.0 });
                return Ok(());
            }
            return Err(e);
        }
    };
    let mpv_url = std::env::var("TACHIPI_MPV_URL")
        .unwrap_or_else(|_| mpv_download_url_for(std::env::consts::OS, mpv_file));
    // ffmpeg: pinned download on EVERY platform (BtbN on Windows/Linux,
    // eugeneware static on macOS — BtbN ships no macOS build), SHA-256
    // verified exactly like mpv. A TACHIPI_FFMPEG_URL override skips the
    // pin. Tuples with no pinned ffmpeg (none of the mpv-supported ones
    // today) skip the download and fall back to a system ffmpeg.
    let ffmpeg_override = std::env::var("TACHIPI_FFMPEG_URL").ok();
    let ffmpeg_pinned = ffmpeg_asset_for(std::env::consts::OS, std::env::consts::ARCH);
    let download_ffmpeg = ffmpeg_override.is_some() || ffmpeg_pinned.is_some();
    let (ffmpeg_url, ffmpeg_want_sha, ffmpeg_kind) = match (&ffmpeg_override, &ffmpeg_pinned) {
        (Some(u), _) => (u.clone(), None, ffmpeg_kind_for_url(u)),
        (None, Some((u, s, k))) => (u.clone(), Some(*s), *k),
        (None, None) => (String::new(), None, FfmpegKind::Zip),
    };
    let _ = fs::remove_dir_all(&tmp);
    let _ = fs::remove_dir_all(&install);
    fs::create_dir_all(&tmp)?;
    fs::create_dir_all(&install)?;

    // mpv (pinned, SHA-256 verified)
    let mpv_pkg = tmp.join(if cfg!(target_os = "linux") { "mpv.AppImage" } else { "mpv.zip" });
    download(&mpv_url, &mpv_pkg, status, 0.0, 0.35)?;
    if sha256_file(&mpv_pkg)? != mpv_sha {
        return Err(anyhow!("downloaded mpv package failed its SHA-256 check — please try again"));
    }
    set(status, Status::Installing { msg: "Unpacking mpv…".into(), frac: 0.35 });
    #[cfg(target_os = "linux")]
    {
        // AppImage: keep it as the executable (its uruntime mounts or
        // self-extracts the bundled mpv, no FUSE required). Mark it
        // executable — zip/tar extraction is not involved, but some HTTP
        // clients/temporary mounts drop the mode bits.
        stage_linux_mpv_appimage(&mpv_pkg, &install)?;
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mpv_tmp = tmp.join("mpv");
        unpack_zip(&mpv_pkg, &mpv_tmp)?;
        #[cfg(target_os = "macos")]
        stage_macos_mpv_bundle(&mpv_tmp, &install)?;
        #[cfg(not(target_os = "macos"))]
        {
            // flatten single top folder if present
            let mpv_top = single_top(&mpv_tmp);
            let mpv_name = if cfg!(windows) { "mpv.exe" } else { "mpv" };
            for name in [mpv_name, "mpv.com"] {
                let src = find_file(&mpv_top, name).unwrap_or_else(|| mpv_top.join(name));
                if src.exists() {
                    let _ = fs::copy(&src, install.join(name));
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(install.join(name), fs::Permissions::from_mode(0o755));
                    }
                }
            }
            if !install.join(mpv_name).exists() {
                return Err(anyhow!("the downloaded mpv package has an unexpected layout"));
            }
        }
        #[cfg(target_os = "macos")]
        {
            let bin = install.join("mpv.app").join("Contents").join("MacOS").join("mpv");
            if !bin.exists() {
                return Err(anyhow!("the downloaded mpv package has an unexpected layout"));
            }
        }
    }

    if download_ffmpeg {
        // ffmpeg (SHA-256 verified unless a dev override URL is set)
        set(status, Status::Installing { msg: "Downloading ffmpeg…".into(), frac: 0.45 });
        let ff_pkg = tmp.join("ffmpeg.pkg");
        download(&ffmpeg_url, &ff_pkg, status, 0.45, 0.9)?;
        if let Some(want) = ffmpeg_want_sha {
            let got = sha256_file(&ff_pkg)?;
            if got != want {
                return Err(anyhow!("downloaded ffmpeg package failed its SHA-256 check (expected {want}, got {got}) — please try again"));
            }
        }
        set(status, Status::Installing { msg: "Unpacking ffmpeg…".into(), frac: 0.92 });
        match ffmpeg_kind {
            FfmpegKind::Zip => {
                let ff_tmp = tmp.join("ffmpeg");
                unpack_zip(&ff_pkg, &ff_tmp)?;
                let ff_top = single_top(&ff_tmp);
                let ff_name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
                let dest = install.join("ffmpeg").join("bin").join(ff_name);
                let Some(src) = find_file(&ff_top, ff_name) else {
                    return Err(anyhow!("the downloaded ffmpeg package has an unexpected layout"));
                };
                if let Some(p) = dest.parent() {
                    let _ = fs::create_dir_all(p);
                }
                fs::copy(&src, &dest)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o755));
                }
            }
            FfmpegKind::TarXz => {
                #[cfg(target_os = "linux")]
                {
                    let ff_tmp = tmp.join("ffmpeg");
                    unpack_tar_xz(&ff_pkg, &ff_tmp)?;
                    let ff_top = single_top(&ff_tmp);
                    let dest = install.join("ffmpeg").join("bin").join("ffmpeg");
                    let Some(src) = find_file(&ff_top, "ffmpeg") else {
                        return Err(anyhow!("the downloaded ffmpeg package has an unexpected layout"));
                    };
                    if let Some(p) = dest.parent() {
                        let _ = fs::create_dir_all(p);
                    }
                    fs::copy(&src, &dest)?;
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o755));
                }
                #[cfg(not(target_os = "linux"))]
                {
                    return Err(anyhow!("a .tar.xz ffmpeg build is only installable on Linux"));
                }
            }
            FfmpegKind::GzBinary => {
                #[cfg(target_os = "macos")]
                {
                    stage_macos_ffmpeg_gz(&ff_pkg, &install)?;
                }
                #[cfg(not(target_os = "macos"))]
                {
                    return Err(anyhow!("a bare-binary .gz ffmpeg build is only installable on macOS"));
                }
            }
        }
    }
    stage_player_scripts(&install);
    let _ = fs::remove_dir_all(&tmp);
    set(status, Status::Installing { msg: "Almost doneâ€¦".into(), frac: 1.0 });
    Ok(())
}

const THUMBFAST_LUA: &str = include_str!("../resources/thumbfast.lua");
const BRIDGE_LUA: &str = include_str!("../resources/tachipi-bridge.lua");

/// Stage the Thumbfast + bridge scripts into `<install>/scripts`
/// (best-effort upstream Thumbfast fetch, embedded copy as fallback).
/// No in-mpv UI script is installed (round 13: uosc removed; the app's
/// HTML chrome is the only player UI).
fn stage_player_scripts(install: &Path) {
    let scripts = install.join("scripts");
    let _ = fs::create_dir_all(&scripts);
    let _ = fs::write(scripts.join("tachipi-bridge.lua"), BRIDGE_LUA);
    let thumb_url = std::env::var("TACHIPI_THUMBFAST_URL")
        .unwrap_or_else(|_| "https://raw.githubusercontent.com/po5/thumbfast/master/thumbfast.lua".into());
    let got: Option<String> = (|| {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("TachiPi/0.1")
            .build()
            .ok()?;
        let text = client.get(&thumb_url).send().ok()?.error_for_status().ok()?.text().ok()?;
        if text.contains("register_script_message") && text.len() > 1024 {
            Some(text)
        } else {
            None
        }
    })();
    let body = got.map(|t| thumbfast_with_headers(&t)).unwrap_or_else(|| THUMBFAST_LUA.to_string());
    let _ = fs::write(scripts.join("thumbfast.lua"), body);
}

/// Linux: keep the signed/pinned AppImage as the player executable and
/// mark it executable. The bundled uruntime mounts the image through FUSE
/// when available and transparently falls back to self-extraction when it
/// is not, so no extra unpack step (or distro package) is required.
/// Linux: unpack the pinned BtbN ffmpeg .tar.xz (bundled static liblzma
/// via the target-gated xz2 dep — no system xz/liblzma needed).
#[cfg(target_os = "linux")]
fn unpack_tar_xz(archive: &Path, tmp: &Path) -> Result<()> {
    fs::create_dir_all(tmp)?;
    let f = File::open(archive)?;
    let xz = xz2::read::XzDecoder::new(f);
    let mut ar = tar::Archive::new(xz);
    ar.set_preserve_permissions(true);
    ar.unpack(tmp)?;
    Ok(())
}

/// macOS: the pinned eugeneware ffmpeg .gz decompresses to a bare Mach-O
/// binary; install it as `<install>/ffmpeg`, executable, ad-hoc re-signed
/// (an unsigned arm64 binary will not run, mirroring the mpv bundle).
#[cfg(target_os = "macos")]
fn stage_macos_ffmpeg_gz(archive: &Path, install: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dest = install.join("ffmpeg");
    let f = File::open(archive)?;
    let mut gz = flate2::read::GzDecoder::new(f);
    std::io::copy(&mut gz, &mut File::create(&dest)?)?;
    let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o755));
    let _ = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-"])
        .arg(&dest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    Ok(())
}

#[cfg(target_os = "linux")]
fn stage_linux_mpv_appimage(src: &Path, install: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dest = install.join("mpv.AppImage");
    fs::copy(src, &dest)?;
    fs::set_permissions(&dest, fs::Permissions::from_mode(0o755))?;
    if !dest.is_file() {
        return Err(anyhow!("the downloaded mpv package has an unexpected layout"));
    }
    Ok(())
}

/// macOS: the official zip contains `mpv.app` (bundle) or a bare `mpv`
/// tree. Copy the whole bundle into the install dir (keeping Info.plist +
/// icon so macOS activation/focus behaves), make the binary executable,
/// and ad-hoc re-sign: extracting a zip strips the original code
/// signature, and an unsigned arm64 binary will not run at all.
#[cfg(target_os = "macos")]
fn stage_macos_mpv_bundle(extracted: &Path, install: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(app) = find_dir_named(extracted, "mpv.app") {
        let dest = install.join("mpv.app");
        copy_tree(&app, &dest)?;
        let bin = dest.join("Contents").join("MacOS").join("mpv");
        let _ = fs::set_permissions(&bin, fs::Permissions::from_mode(0o755));
        let _ = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-", "--deep"])
            .arg(&dest)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        return Ok(());
    }
    if let Some(src) = find_file(extracted, "mpv") {
        let dest = install.join("mpv");
        fs::copy(&src, &dest)?;
        let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o755));
        let _ = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&dest)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        return Ok(());
    }
    Err(anyhow!("the downloaded mpv package has an unexpected layout"))
}

#[cfg(target_os = "macos")]
fn find_dir_named(dir: &Path, name: &str) -> Option<PathBuf> {
    let direct = dir.join(name);
    if direct.is_dir() {
        return Some(direct);
    }
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if let Some(f) = find_dir_named(&p, name) {
                    return Some(f);
                }
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn copy_tree(src: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    for e in fs::read_dir(src)?.flatten() {
        let p = e.path();
        let out = dest.join(e.file_name());
        if p.is_dir() {
            copy_tree(&p, &out)?;
        } else {
            fs::copy(&p, &out)?;
        }
        if let Ok(md) = e.metadata() {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&out, fs::Permissions::from_mode(md.permissions().mode()));
        }
    }
    Ok(())
}

/// Apply the TachiPi patches to a freshly downloaded Thumbfast copy:
/// forward headers from `user-data/tachipi/http-headers`, and have
/// custom-renderer renders report the validated `.bgra` file. Skip
/// each replacement when its marker is already present.
fn thumbfast_with_headers(src: &str) -> String {
    let mut out = src.to_string();
    if !out.contains("user-data/tachipi/http-headers") {
        out = out.replacen(
            "    if os_name == \"windows\" or pre_0_33_0 then\n        table.insert(args, \"--input-ipc-server=\"..options.socket)",
            "    local user_headers = mp.get_property(\"user-data/tachipi/http-headers\") or options.user_headers\n    if user_headers ~= nil and user_headers ~= \"\" then\n        table.insert(args, \"--http-header-fields=\"..user_headers)\n    end\n\n    if os_name == \"windows\" or pre_0_33_0 then\n        table.insert(args, \"--input-ipc-server=\"..options.socket)",
            1,
        );
    }
    if !out.contains("thumbnail=options.thumbnail..\".bgra\"") {
        out = out.replacen(
            "thumbnail=options.thumbnail, overlay_id=options.overlay_id})",
            "thumbnail=options.thumbnail..\".bgra\", overlay_id=options.overlay_id})",
            1,
        );
    }
    out
}

fn single_top(dir: &Path) -> PathBuf {
    if let Ok(rd) = fs::read_dir(dir) {
        let entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        if entries.len() == 1 && entries[0].is_dir() {
            return entries[0].clone();
        }
    }
    dir.to_path_buf()
}

fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let direct = dir.join(name);
    if direct.exists() {
        return Some(direct);
    }
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if let Some(f) = find_file(&p, name) {
                    return Some(f);
                }
            }
        }
    }
    None
}


// ---------- mpv process control (JSON IPC) ----------

impl PlayerManager {
    /// Spawn mpv embedded in `parent_hwnd` (Windows) or as its own window.
    /// `mpv_args` are extension-supplied (Aniyomi `Video.mpvArgs`) â€” callers
    /// must pass them through `source::filter_mpv_args` first. `sub_tracks` /
    /// `audio_tracks` are external track URLs added on load.
    pub fn open(&self, url: &str, headers: &[(String, String)], mpv_args: &[(String, String)], sub_tracks: &[String], audio_tracks: &[String], start_secs: f64, parent_hwnd: Option<isize>, bounds: Option<(i32, i32, i32, i32)>) -> Result<()> {
        let bin = self.mpv_binary().ok_or_else(|| anyhow!("mpv player is not installed â€” install it from Settings â†’ Anime"))?;
        // Kill the previous mpv but KEEP the host window (see stop_child).
        self.stop_child();
        // Fresh session + fresh pipe name per spawn (Todo.md: after an
        // Esc-killed fullscreen session the next open sat on "Starting
        // playerâ€¦" forever). A wedged previous mpv could still own the
        // old pipe name, and the old observer could still hold its read
        // half; a unique name + cleared writer guarantees the new duplex
        // connects to THIS instance.
        self.stop_requested.store(false, Ordering::SeqCst);
        self.standalone_fs.store(false, Ordering::SeqCst);
        self.popup_hidden.store(false, Ordering::SeqCst);
        // last_standalone survives into this spawn on purpose (see
        // stop_child): it seeds the standalone window's initial geometry.
        *self.ipc_writer.lock().unwrap() = None;
        let ipc = ipc_address_unique();
        self.set_ipc(ipc.clone());
        if let Some(p) = self.log_path().parent() {
            let _ = fs::create_dir_all(p);
        }
        let log = File::create(self.log_path()).ok().or_else(|| File::create(if cfg!(windows) { "nul" } else { "/dev/null" }).ok());
        // Clean up any uosc bundle left by a pre-round-13 install, then
        // spawn bare: --no-config + --osc=no below means mpv loads NO UI
        // scripts of its own â€” the app's HTML chrome (windowed bar +
        // fullscreen bar) is the only player UI, in both modes.
        self.remove_stale_uosc();
        let mut cmd = Command::new(&bin);
        cmd.arg("--idle=yes")
            .arg("--keep-open=yes")
            .arg("--no-config")
            .arg("--input-terminal=no")
            .arg("--input-default-bindings=no")
            .arg(format!("--input-ipc-server={ipc}"));
        cmd.arg("--script-opts=osdbar=no")
            .arg("--osd-bar=no")
            .arg("--osc=no");
        // Thumbfast seekbar previews + bridge (Todo.md): explicit --script
        // loads survive --no-config. Thumbfast needs network + its own mpv
        // binary path (it spawns a thumbnailer subprocess from `mpv_path`).
        let scripts = self.ensure_scripts();
        if scripts.len() == 2 {
            for s in &scripts {
                cmd.arg(format!("--script={}", s.display()));
            }
            if let Some(mpv_bin) = self.mpv_binary() {
                cmd.arg(format!("--script-opts=thumbfast:network=yes,thumbfast:mpv_path={}", mpv_bin.display()));
            } else {
                cmd.arg("--script-opts=thumbfast:network=yes");
            }
        }
        // Embedded playback: render into our child host window (--wid) on Windows.
        // macOS/Linux: mpv opens its own borderless window, kept on top and
        // positioned exactly over #player-host by `player_layout` (the
        // frontend reports the stage rect after every render/resize). The
        // app's HTML chrome lives outside that rect, so it stays clickable.
        let host_hwnd = parent_hwnd.unwrap_or(0);
        let embedded = host_hwnd != 0 && self.video_host() != 0;
        if embedded {
            if let Some(b) = bounds {
                self.layout_video_host(host_hwnd, b);
            }
            cmd.arg(format!("--wid={}", self.video_hwnd.lock().unwrap()));
        } else {
            // Standalone mpv window: size/position are managed by the
            // frontend via player_layout -> `set_property geometry`. Start
            // with a sane size; the real rect arrives immediately after the
            // player renders.
            let (gx, gy, gw, gh) = bounds.unwrap_or((0, 0, 960, 540));
            #[cfg(windows)]
            {
                // Windows standalone fallback (no host HWND): keep the old
                // behavior — caller-provided bounds are window-local and
                // unused on this path, so just take the size.
                let _ = (gx, gy);
                cmd.arg(format!("--geometry={gw}x{gh}"));
            }
            #[cfg(not(windows))]
            {
                // The x/y in `bounds` are window-local CSS px, which is not
                // what mpv wants on macOS/Linux; only take the size here and
                // let player_layout place it in screen physical px. When a
                // real stage rect was already reported (`last_standalone`
                // holds SCREEN physical px in mpv geometry coords, macOS
                // flip included), seed the initial window with it so an
                // episode switch doesn't flash a top-left 960x540 window.
                let _ = (gx, gy);
                let cached = (*self.last_standalone.lock().unwrap()).filter(|b| b.0 >= 0 && b.1 >= 0 && b.2 > 0 && b.3 > 0);
                match cached {
                    Some((cx, cy, cw, ch)) => {
                        cmd.arg(format!("--geometry={cw}x{ch}+{cx}+{cy}"));
                    }
                    None => {
                        cmd.arg(format!("--geometry={gw}x{gh}"));
                    }
                }
                // Look like the embedded Windows video surface: no titlebar
                // or border, always above the app window (it is a separate
                // top-level window), and never steal focus on spawn so the
                // app's keyboard shortcuts keep working immediately.
                cmd.arg("--border=no")
                    .arg("--ontop")
                    .arg("--focus-on-open=no");
                // macOS: keep the standalone mpv window as an accessory so it
                // doesn't steal focus/activation from the Tauri window, join
                // every Space (so it stays visible when the app goes native
                // fullscreen), and use the whole screen frame (not the
                // Dock/menu-bar-inset visible frame) so our screen-coordinate
                // math lines up.
                #[cfg(target_os = "macos")]
                cmd.arg("--macos-app-activation-policy=accessory")
                    .arg("--on-all-workspaces")
                    .arg("--macos-geometry-calculation=whole");
            }
        }
        if !headers.is_empty() {
            let joined = headers.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join(",");
            cmd.arg(format!("--http-header-fields={joined}"));
        }
        // Extension mpv options (pre-filtered): `--key=value` before the URL.
        for (k, v) in mpv_args {
            let k = k.trim().trim_start_matches('-');
            if k.is_empty() {
                continue;
            }
            if v.is_empty() {
                cmd.arg(format!("--{k}"));
            } else {
                cmd.arg(format!("--{k}={v}"));
            }
        }
        // NOTE: --sub-add is NOT a valid mpv option (it's an IPC command);
        // passing it made mpv exit fatally before rendering anything â€”
        // every episode with subtitle tracks (streamed or downloaded)
        // failed to play. The CLI list options are --sub-files-append /
        // --audio-files-append. A bogus track URL then fails soft (track
        // skipped) instead of killing playback.
        for u in sub_tracks {
            if !u.trim().is_empty() {
                cmd.arg(format!("--sub-files-append={u}"));
            }
        }
        for u in audio_tracks {
            if !u.trim().is_empty() {
                cmd.arg(format!("--audio-files-append={u}"));
            }
        }
        if start_secs > 0.5 {
            cmd.arg(format!("--start={:.1}", start_secs));
        }
        cmd.arg(url);
        cmd.stdin(Stdio::null());
        if let Some(mut f) = log {
            // Embedding outcome into the same log mpv writes to â€” makes a
            // silent standalone fallback diagnosable after the fact.
            let _ = writeln!(f, "[tachipi] mpv embedded={} parent_hwnd={} host={}", embedded, host_hwnd, self.video_hwnd.lock().unwrap());
            let err = f.try_clone().unwrap_or_else(|_| File::create(if cfg!(windows) { "nul" } else { "/dev/null" }).unwrap());
            cmd.stdout(Stdio::from(f)).stderr(Stdio::from(err));
        } else {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        #[cfg(target_os = "linux")]
        if embedded {
            // Embedded rendering targets our X11 host window via --wid; a
            // Wayland VO would ignore --wid and open its own toplevel, so
            // keep the child on X11 (DISPLAY is inherited).
            cmd.env_remove("WAYLAND_DISPLAY");
        }
        let child = cmd.spawn()?;
        *self.child.lock().unwrap() = Some(child);
        Ok(())
    }

    pub fn command(&self, cmd: &[serde_json::Value]) -> Result<()> {
        let ipc = self.ipc_name();
        if ipc.is_empty() {
            return Err(anyhow!("player is not running"));
        }
        let line = serde_json::json!({ "command": cmd }).to_string() + "\n";
        // Fresh short-lived connection per command (see ipc_writer docs):
        // connect -> write -> read reply -> close. A wedged long-lived
        // connection can never take controls down with it. Serialised by
        // the lock so concurrent commands don't interleave.
        let _guard = self.ipc_writer.lock().map_err(|_| anyhow!("player IPC lock poisoned"))?;
        // Bounded connect retry: right after spawn (episode switch) the
        // pipe may not exist yet ("os error 2"). Retry ~2.5s before giving up.
        let (mut rd, mut wr) = {
            let deadline = Instant::now() + Duration::from_millis(2500);
            let mut last_err: Option<anyhow::Error> = None;
            let mut conn = None;
            while Instant::now() < deadline {
                match connect_ipc_duplex(&ipc) {
                    Ok(c) => { conn = Some(c); break; }
                    Err(e) => { last_err = Some(e); std::thread::sleep(Duration::from_millis(50)); }
                }
            }
            match conn {
                Some(c) => c,
                None => return Err(anyhow!("player IPC connect failed: {}", last_err.map(|e| e.to_string()).as_deref().unwrap_or("pipe not found"))),
            }
        };
        wr.write_all(line.as_bytes()).map_err(|e| anyhow!("player IPC write failed: {e}"))?;
        // Drain the reply (best-effort, short): mpv replies with one JSON
        // line per command. Reading it also proves liveness and frees
        // mpv's writer. Bounded: read at most one line, and only while
        // data is already available-ish â€” a blocking read here is fine
        // because every mpv command replies; if it never does, the
        // session is dead anyway and the caller surfaces an error via
        // the next command. Use a short manual poll via read() retries.
        let mut buf = vec![0u8; 4096];
        let mut acc = String::new();
        for _ in 0..40 {
            match rd.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    acc.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if acc.contains('\n') {
                        if let Some(first) = acc.lines().next() {
                            if first.contains("\"error\"") && !first.contains("\"success\"") {
                                return Err(anyhow!("mpv command failed: {first}"));
                            }
                        }
                        break;
                    }
                }
                Err(ref e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    // Unix sockets carry a short SO_RCVTIMEO (see
                    // connect_ipc_duplex) so blocked drains stay bounded;
                    // timeout just means "no reply yet", not a failure.
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(anyhow!("player IPC read failed: {e}")),
            }
        }
        Ok(())
    }

    /// (Removed: commands no longer share the observer's connection â€”
    /// see ipc_writer docs. Kept the lock field serialising fresh
    /// per-command connections.)

    pub fn pause_toggle(&self) -> Result<()> {
        self.command(&[serde_json::json!("cycle"), serde_json::json!("pause")])
    }
    #[allow(dead_code)]
    pub fn set_paused(&self, paused: bool) -> Result<()> {
        self.command(&[serde_json::json!("set_property"), serde_json::json!("pause"), serde_json::json!(paused)])
    }
    pub fn seek(&self, secs: f64) -> Result<()> {
        self.command(&[serde_json::json!("seek"), serde_json::json!(secs), serde_json::json!("absolute")])
    }
    #[allow(dead_code)]
    pub fn seek_relative(&self, delta: f64) -> Result<()> {
        self.command(&[serde_json::json!("seek"), serde_json::json!(delta), serde_json::json!("relative")])
    }
    pub fn set_volume(&self, vol: i64) -> Result<()> {
        self.command(&[serde_json::json!("set_property"), serde_json::json!("volume"), serde_json::json!(vol.clamp(0, 130))])
    }
    pub fn set_speed(&self, speed: f64) -> Result<()> {
        anyhow::ensure!(speed.is_finite() && (0.25..=4.0).contains(&speed), "speed must be between 0.25 and 4.0");
        self.command(&[serde_json::json!("set_property"), serde_json::json!("speed"), serde_json::json!(speed)])
    }
    pub fn set_track(&self, kind: &str, track_id: i64) -> Result<()> {
        let prop = match kind {
            "sub" => "sid",
            "audio" => "aid",
            _ => return Err(anyhow!("unknown track kind")),
        };
        // track_id -1 = "None/off" (mpv wants the literal string "no").
        let value = if track_id < 0 {
            serde_json::json!("no")
        } else {
            serde_json::json!(track_id)
        };
        self.command(&[serde_json::json!("set_property"), serde_json::json!(prop), value])
    }

    /// Toggle mpv's own fullscreen. With embedded (`--wid`) playback this
    /// asks mpv to fullscreen the *host child window* â€” which the desktop
    /// compositor cannot do for a child, so it is a no-op visually; the
    /// frontend instead fullscreens the Tauri window and re-layouts the
    /// host (see `player_toggle_fullscreen`). This IPC toggle covers the
    /// standalone-mpv fallback window (Windows fallback only: macOS/Linux
    /// drive the separate player window via `layout_standalone` instead).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn toggle_fullscreen(&self) -> Result<()> {
        self.command(&[serde_json::json!("cycle"), serde_json::json!("fullscreen")])?;
        // Track the standalone window fullscreen state so the UI can show
        // the correct button label without round-tripping an IPC property read.
        self.standalone_fs.fetch_xor(true, Ordering::SeqCst);
        Ok(())
    }

    /// Current standalone-window fullscreen state (Windows standalone
    /// fallback). Windows embedded + macOS/Linux never use this; kept for
    /// the frontend status DTO.
    #[allow(dead_code)]
    pub fn standalone_fullscreen(&self) -> bool {
        self.standalone_fs.load(Ordering::SeqCst)
    }

    /// Ask the bridge for a Thumbfast preview at `secs` (seekbar hover,
    /// Todo.md). The render JSON comes back via the observer as a
    /// `tachipi-thumb-render` script message (see commands.rs).
    pub fn thumbnail(&self, secs: f64) -> Result<()> {
        // mpv normalizes script names by turning "-" into "_" (the bridge
        // script loads as "tachipi_bridge"); addressing "tachipi-bridge"
        // silently drops the message.
        self.command(&[
            serde_json::json!("script-message-to"),
            serde_json::json!("tachipi_bridge"),
            serde_json::json!("thumb-at"),
            // mpv script-message args are strings-only: a JSON number is
            // rejected with "argument 3 has incompatible type" (seen in
            // player.log on every hover) and the bridge never fires.
            serde_json::json!(format!("{secs}")),
        ])
    }

}

/// Convert a Thumbfast raw-BGRA thumbnail file to a PNG data URL.
/// Returns None when the file is missing/mismatched (the thumbnailer
/// may still be writing it).
pub fn bgra_file_to_png_data_url(path: &str, w: u32, h: u32) -> Option<String> {
        if w == 0 || h == 0 || w > 4096 || h > 4096 {
            return None;
        }
        let raw = std::fs::read(path).ok()?;
        let expect = (w as usize) * (h as usize) * 4;
        if raw.len() < expect {
            return None;
        }
        // Raw BGRA -> RGBA swap.
        let mut rgba = Vec::with_capacity(expect);
        for px in raw[..expect].chunks_exact(4) {
            rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        let img = image::RgbaImage::from_raw(w, h, rgba)?;
        let mut png: Vec<u8> = Vec::new();
        {
            use std::io::Cursor;
            img.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
        }
        let b64 = (|| {
            const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut s = String::with_capacity(png.len() * 4 / 3 + 4);
            for ch in png.chunks(3) {
                let b0 = ch[0] as u32;
                let b1 = *ch.get(1).unwrap_or(&0) as u32;
                let b2 = *ch.get(2).unwrap_or(&0) as u32;
                let n = (b0 << 16) | (b1 << 8) | b2;
                s.push(T[(n >> 18) as usize & 63] as char);
                s.push(T[(n >> 12) as usize & 63] as char);
                s.push(if ch.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
                s.push(if ch.len() > 2 { T[n as usize & 63] as char } else { '=' });
            }
            s
        })();
        Some(format!("data:image/png;base64,{b64}"))
}

impl PlayerManager {
    /// Clear the current Thumbfast preview (hover ended).
    pub fn thumbnail_clear(&self) -> Result<()> {
        self.command(&[
            serde_json::json!("script-message-to"),
            serde_json::json!("thumbfast"),
            serde_json::json!("clear"),
        ])
    }

    // (flash_uosc_ui / set_uosc_min_visibility / probe_scripts removed
    // with uosc in round 13.)
}

/// Unique per-spawn IPC address: a fixed name lets a wedged previous mpv
/// (e.g. after Esc closed the reader mid-fullscreen) keep owning the pipe,
/// so the new observer connects to a zombie and playback never starts.
fn ipc_address_unique() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    #[cfg(windows)]
    {
        format!(r"\\.\pipe\tachipi-mpv-{}-{}", std::process::id(), n)
    }
    #[cfg(not(windows))]
    {
        let dir = dirs::runtime_dir().unwrap_or_else(std::env::temp_dir);
        dir.join(format!("tachipi-mpv-{}-{}.sock", std::process::id(), n)).to_string_lossy().to_string()
    }
}

// (ipc_address removed: per-spawn unique names supersede the fixed one â€”
// see ipc_address_unique.)

/// Open a duplex IPC connection (read+write, synchronous), read half with
/// a short read timeout so bounded reply-drains can't hang forever.
/// Used both for the observer's long-lived event connection and for fresh
/// per-command connections (see ipc_writer docs for why both exist).
#[cfg(windows)]
fn connect_ipc_duplex(ipc: &str) -> Result<(Box<dyn Read + Send>, Box<dyn Write + Send>)> {
    let f = fs::OpenOptions::new().read(true).write(true).open(ipc)?;
    // Synchronous handles (overlapped reads fail instantly under Rust std);
    // reply-drain bounds are enforced by callers' capped loops.
    let w = f.try_clone()?;
    Ok((Box::new(f), Box::new(w)))
}

#[cfg(not(windows))]
fn connect_ipc_duplex(ipc: &str) -> Result<(Box<dyn Read + Send>, Box<dyn Write + Send>)> {
    use std::os::unix::net::UnixStream;
    let s = UnixStream::connect(ipc)?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(250)));
    let w = s.try_clone()?;
    Ok((Box::new(s), Box::new(w)))
}


/// Observe mpv properties on a worker thread; `on_event` receives raw IPC
/// event objects (already filtered to events/property changes).
/// Keeps ONE long-lived connection purely for draining events; commands go
/// through `command()`'s fresh connections (see ipc_writer docs â€” proven
/// necessary: the long-lived connection wedges after the first pause).
/// Subscriptions are issued on THIS connection (mpv ties them to the
/// subscribing connection â€” a closed fresh connection would take its
/// subscription with it); only the observer writes on it, so it never
/// wedges the way command traffic did.
pub fn spawn_observer<F>(mgr: std::sync::Weak<PlayerManager>, mut on_event: F)
where
    F: FnMut(serde_json::Value) + Send + 'static,
{
    std::thread::spawn(move || {
        let Some(mgr) = mgr.upgrade() else { return };
        // Session captured at spawn: once a new episode opens (or playback
        // stops) this observer must go silent â€” otherwise a late
        // time-pos/eof from the OLD episode seeks/saves the NEW one.
        let session = mgr.session();
        let alive = |m: &PlayerManager| !m.stop_requested.load(Ordering::SeqCst) && m.session() == session;
        let mut stream: Option<Box<dyn Read + Send>> = None;
        let started = Instant::now();
        let ipc = mgr.ipc_name();
        let mut last_err = String::new();
        while started.elapsed() < Duration::from_secs(15) {
            if !alive(&mgr) {
                return;
            }
            match connect_ipc_duplex(&ipc) {
                Ok((r, mut w)) => {
                    // Subscribe on THIS connection (see docs), then drain.
                    use std::io::Write as _;
                    for (id, prop) in [(1, "time-pos"), (2, "duration"), (3, "pause"), (4, "track-list"), (5, "eof-reached"), (6, "volume"), (7, "sid"), (8, "aid"), (9, "speed")] {
                        let line = serde_json::json!({ "command": ["observe_property", id, prop] }).to_string();
                        let _ = w.write_all(line.as_bytes()).and_then(|_| w.write_all(b"\n"));
                    }
                    drop(w);
                    stream = Some(r);
                    break;
                }
                Err(e) => {
                    last_err = e.to_string();
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        }
        let Some(stream) = stream else {
            let _ = &last_err;
            return;
        };
        let mut reader = BufReader::new(stream);
        let mut lines_seen = 0u64;
        // NOTE: unix sockets use a short SO_RCVTIMEO (see connect_ipc_duplex)
        // so reply-drains are bounded. A timeout is NOT end-of-stream and
        // must not kill the observer: that silently froze progress/pause
        // tracking on macOS/Linux after ~250 ms of playback without property
        // changes. Read raw bytes (not `lines()`/`read_line`) so a timeout
        // that splits a line — even mid-UTF-8 in a track title — keeps the
        // partial bytes for the next read instead of erroring out.
        let mut buf: Vec<u8> = Vec::new();
        loop {
            if !alive(&mgr) {
                break;
            }
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&buf);
                    if !text.trim().is_empty() {
                        lines_seen += 1;
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(text.trim()) {
                            if v.get("event").is_some() || v.get("name").is_some() {
                                on_event(v);
                            }
                        }
                    }
                    buf.clear();
                }
                Err(ref e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => break,
            }
        }
        let _ = lines_seen;
    });
}

// ---------- embedded video host window (Windows) ----------
//
// mpv renders into a child HWND passed via --wid. The host must be a
// CHILD of the main window (not the main window itself: the WebView2
// surface covers the client area, so --wid=<main> hid the video).
// The class is registered once per process; the instance is created
// lazily on first playback, positioned by layout_video_host_impl, and
// destroyed when playback stops.

#[cfg(windows)]
const VIDEO_HOST_CLASS: &str = "TachiPiMpvVideoHost";

#[cfg(windows)]
unsafe extern "system" fn host_window_proc(hwnd: windows::Win32::Foundation::HWND, msg: u32, wparam: windows::Win32::Foundation::WPARAM, lparam: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::HWND as WHWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GW_CHILD, GetWindow, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
        WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_MBUTTONDOWN, WM_MBUTTONUP,
        WM_RBUTTONDOWN, WM_RBUTTONUP,
    };
    // mpv renders into a child window it creates inside this host (--wid).
    // Pure DefWindowProc on the host swallows clicks aimed at the video
    // surface, so forward pointer/keyboard messages to mpv's child window
    // when one exists. Child lookup is by walking GW_CHILD â€” cheap enough
    // at input-event rates.
    const FORWARD: &[u32] = &[
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP,
        WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_MOUSEHWHEEL,
        WM_KEYDOWN, WM_KEYUP,
    ];
    if FORWARD.contains(&msg) {
        // Find mpv's render child (skip ourselves; the host's only child
        // in practice is mpv's).
        let child = unsafe { GetWindow(hwnd, GW_CHILD) };
        if let Ok(child) = child {
            if child != WHWND::default() && child != hwnd {
                // Host and child share the same client origin when mpv
                // fills the host; forward lparam unchanged.
                unsafe {
                    return windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                        child, msg, Some(wparam), Some(lparam));
                }
            }
        }
    }
    // (Focus forwarding omitted: the forwarded input messages above are
    // what mpv's VO input needs; SetFocus is not in the enabled windows
    // crate features.)
    unsafe { windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(windows)]
fn register_video_host_class() -> bool {
    use windows::Win32::Foundation::HINSTANCE;
    use windows::Win32::UI::WindowsAndMessaging::{RegisterClassW, WNDCLASSW};
    use windows::core::PCWSTR;
    // Register ONCE per process: a second RegisterClassW for the same name
    // fails (ERROR_CLASS_ALREADY_EXISTS) â€” previously that silently flipped
    // every later open() to the standalone-window fallback.
    static ONCE: std::sync::Once = std::sync::Once::new();
    static OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    ONCE.call_once(|| {
        let name: Vec<u16> = VIDEO_HOST_CLASS.encode_utf16().chain(std::iter::once(0)).collect();
        let hinstance = unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None) }
            .map(|h| HINSTANCE(h.0))
            .unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(host_window_proc),
            hInstance: hinstance,
            lpszClassName: PCWSTR(name.as_ptr()),
            ..Default::default()
        };
        let atom = unsafe { RegisterClassW(&wc) };
        OK.store(atom != 0, std::sync::atomic::Ordering::SeqCst);
    });
    OK.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(windows)]
fn ensure_video_host_impl(mgr: &PlayerManager, parent_hwnd: isize) -> isize {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_VISIBLE};
    use windows::core::PCWSTR;
    if parent_hwnd == 0 {
        return 0;
    }
    let mut slot = mgr.video_hwnd.lock().unwrap();
    if *slot != 0 {
        // Revalidate: a destroyed/stale handle (host destroyed cross-thread
        // by stop_process, or parent recreated) must not be handed to mpv â€”
        // it would fail to render there and open its own window instead.
        use windows::Win32::UI::WindowsAndMessaging::{GetParent, IsWindow, SetParent};
        let existing = HWND(*slot as *mut core::ffi::c_void);
        if unsafe { IsWindow(Some(existing)) }.as_bool() {
            let parent = HWND(parent_hwnd as *mut core::ffi::c_void);
            if unsafe { GetParent(existing) } != Ok(parent) {
                let _ = unsafe { SetParent(existing, Some(parent)) };
            }
            return *slot;
        }
        *slot = 0;
    }
    if !register_video_host_class() {
        return 0;
    }
    let name: Vec<u16> = VIDEO_HOST_CLASS.encode_utf16().chain(std::iter::once(0)).collect();
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(name.as_ptr()),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            // Start 1x1 in the corner: the real #player-host rect arrives via
            // player_layout right after the player render. Any larger initial
            // rect paints a black box over the app until (unless) it comes.
            0,
            0,
            1,
            1,
            Some(HWND(parent_hwnd as *mut core::ffi::c_void)),
            None,
            None,
            None,
        )
    };
    let Ok(hwnd) = hwnd else { return 0 };
    *slot = hwnd.0 as isize;
    hwnd.0 as isize
}

#[cfg(windows)]
fn layout_video_host_impl(slot: &Arc<Mutex<isize>>, parent_hwnd: isize, bounds: (i32, i32, i32, i32)) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetParent, SetParent, SetWindowPos, ShowWindow, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE};
    let hwnd_val = *slot.lock().unwrap();
    if hwnd_val == 0 || parent_hwnd == 0 {
        return;
    }
    let (x, y, w, h) = bounds;
    let hwnd = HWND(hwnd_val as *mut core::ffi::c_void);
    let parent = HWND(parent_hwnd as *mut core::ffi::c_void);
    unsafe {
        // Zero bounds (reader closed, or #player-host not laid out yet) must
        // HIDE the native child. Previously this returned early leaving the
        // host visible at its last rect â€” with the old full-window initial
        // rect that painted a black box over the entire app.
        if w <= 0 || h <= 0 {
            let _ = ShowWindow(hwnd, SW_HIDE);
            return;
        }
        if GetParent(hwnd) != Ok(parent) {
            let _ = SetParent(hwnd, Some(parent));
        }
        // Insert-after = HWND_TOP (null handle) keeps the video above the
        // WebView2 child surface when the webview re-raises itself on resize.
        let _ = SetWindowPos(hwnd, Some(HWND(std::ptr::null_mut())), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    }
}


/// Apply the popup cutout: clip a hole out of the embedded video
/// windows' regions (the host window AND mpv's render child inside it —
/// mpv paints into the child, so a host-only region would be ignored)
/// so the HTML popup (CSS z-index above the video) shows through at
/// that spot. Playback size/position never changes. Restores full
/// regions when no cutout is set. Region handles are owned by the
/// window after a successful SetWindowRgn — never delete them.
#[cfg(windows)]
fn apply_overlay_cutout_impl(
    slot: &Arc<Mutex<isize>>,
    last_bounds: &Arc<Mutex<(i32, i32, i32, i32)>>,
    cutout: &Arc<Mutex<Option<(i32, i32, i32, i32)>>>,
) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{
        CombineRgn, CreateRectRgn, DeleteObject, SetWindowRgn, RGN_DIFF,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindow, GetWindowRect, GW_CHILD, GW_HWNDNEXT, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, IsWindow,
    };
    let host_val = *slot.lock().unwrap();
    if host_val == 0 {
        return;
    }
    let host = HWND(host_val as *mut core::ffi::c_void);
    let (hx, hy, hw, hh) = *last_bounds.lock().unwrap();
    let cut = *cutout.lock().unwrap();
    if hw <= 0 || hh <= 0 {
        return;
    }
    // Windows to clip: the host itself plus every descendant (mpv's
    // render child fills the host; its region is what actually gates
    // painting/hit-testing).
    let mut targets: Vec<HWND> = vec![host];
    unsafe {
        let mut child = GetWindow(host, GW_CHILD).unwrap_or_default();
        let mut guard = 0;
        while child != HWND::default() && guard < 16 {
            targets.push(child);
            child = GetWindow(child, GW_HWNDNEXT).unwrap_or_default();
            guard += 1;
        }
    }
    // Host window rect in screen coords (borderless child: client ==
    // window rect). Descendant offsets are relative to it.
    let mut host_rect = windows::Win32::Foundation::RECT::default();
    unsafe {
        let _ = GetWindowRect(host, &mut host_rect);
    }
    for win in targets {
        unsafe {
            let mut wr = windows::Win32::Foundation::RECT::default();
            if GetWindowRect(win, &mut wr).is_err() {
                continue;
            }
            let ww = wr.right - wr.left;
            let wh = wr.bottom - wr.top;
            if ww <= 0 || wh <= 0 {
                continue;
            }
            // This window's client origin in MAIN-WINDOW client coords.
            // Host: (hx,hy) by construction. mpv's render child: its
            // offset inside the host (letterbox inset) + host origin.
            let (base_x, base_y) = if win == host {
                (hx, hy)
            } else {
                (hx + (wr.left - host_rect.left), hy + (wr.top - host_rect.top))
            };
            let full = CreateRectRgn(0, 0, ww, wh);
            let region = match cut {
                Some((cx, cy, cw, ch)) if cw > 0 && ch > 0 => {
                    let lx = cx - base_x;
                    let ly = cy - base_y;
                    let hole = CreateRectRgn(lx, ly, lx + cw, ly + ch);
                    let comb = CreateRectRgn(0, 0, 0, 0);
                    let _ = CombineRgn(Some(comb), Some(full), Some(hole), RGN_DIFF);
                    let _ = DeleteObject(hole.into());
                    comb
                }
                _ => full,
            };
            let hr = if IsWindow(Some(win)).as_bool() { SetWindowRgn(win, Some(region), true) } else { 0 };
            if hr == 0 {
                let _ = DeleteObject(region.into());
            }
            let _ = SetWindowPos(win, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
        }
    }
}

#[cfg(windows)]
fn destroy_video_host_impl(slot: &Arc<Mutex<isize>>) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
    let mut guard = slot.lock().unwrap();
    if *guard != 0 {
        let hwnd = HWND(*guard as *mut core::ffi::c_void);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        *guard = 0;
    }
}

// ---------- embedded video host window (Linux/X11) ----------
//
// mpv embeds on X11 exactly like on win32 (mpv manual, --wid=<ID>): the ID
// is an X11 Window, mpv creates its own child window inside it and resizes
// that child to cover the parent fully, following the parent's size via
// ConfigureNotify. So the Linux host is a plain child X window of the main
// window, positioned by layout over #player-host like the Windows HWND.
//
// Requirements and fallbacks:
// - An X11 session. Wayland clients cannot be parented or positioned, and
//   mpv's Wayland VO ignores --wid, so lib.rs forces GDK_BACKEND=x11 when
//   XWayland is available (DISPLAY set inside a Wayland session) and the
//   Tauri window is then a real X11 window whose XID we parent to. With no
//   X11 display at all, ensure returns 0 and playback uses the standalone
//   overlay window path (macOS-style), unchanged.
// - No link-time libX11/libXext dependency: everything is resolved with
//   dlopen at runtime on a dedicated Display connection, so builds never
//   need libx11-dev and a missing library degrades to the standalone path
//   instead of failing to start. The connection is serialised by a mutex;
//   XInitThreads + a swallowing X error handler guarantee a stale XID can
//   never hit libX11's default handler (which exits the process).
// - Popup cutout uses the X Shape extension (XShapeCombineRectangles)
//   through libXext when present, shaping the host AND mpv's render child
//   inside it (the X11 analogue of the Windows region cutout, which also
//   clips host + descendants). Without libXext shaping is skipped and the
//   popup simply paints under playback (playback itself is unaffected).

/// Pure: should the app run GTK on X11 (via XWayland) so the main window
/// is an X11 window the Linux player can embed into? Only inside a Wayland
/// session that also provides XWayland (DISPLAY set), only when the user
/// has not already chosen a GDK backend, and never when the embedded
/// player was explicitly disabled.
#[cfg(any(target_os = "linux", test))]
fn linux_should_force_x11(gdk_backend: Option<&str>, wayland_display: Option<&str>, display: Option<&str>, disabled: bool) -> bool {
    !disabled && gdk_backend.is_none() && wayland_display.is_some() && display.is_some()
}

/// Linux startup: force GTK's X11 backend when that is what makes the
/// embedded (child-window) player possible — the same end state Windows
/// gets from its native HWND hosting. No-op on X11 sessions (already X11),
/// when the user picked a backend, when XWayland is unavailable, or when
/// TACHIPI_DISABLE_X11_EMBED is set (native Wayland + standalone player).
#[cfg(target_os = "linux")]
pub fn prepare_linux_display_backend() {
    let nonempty = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let disabled = std::env::var_os("TACHIPI_DISABLE_X11_EMBED").is_some();
    if linux_should_force_x11(
        nonempty("GDK_BACKEND").as_deref(),
        nonempty("WAYLAND_DISPLAY").as_deref(),
        nonempty("DISPLAY").as_deref(),
        disabled,
    ) {
        std::env::set_var("GDK_BACKEND", "x11");
        eprintln!("[tachipi] using the X11 (XWayland) backend so the mpv player embeds in the window like on Windows; set TACHIPI_DISABLE_X11_EMBED=1 to use native Wayland instead");
    }
}

/// Rectangles (host-local px) that stay visible after cutting `cut`
/// (host-local px) out of a `w`x`h` host: the full host when there is no
/// cutout or it misses the host, otherwise up to four rectangles around
/// the (clamped) hole — the same decomposition a window-region cutout
/// produces on Windows.
#[cfg(any(target_os = "linux", test))]
fn cutout_visible_rects(w: i32, h: i32, cut: Option<(i32, i32, i32, i32)>) -> Vec<(i32, i32, i32, i32)> {
    if w <= 0 || h <= 0 {
        return Vec::new();
    }
    let full = vec![(0, 0, w, h)];
    let Some((cx, cy, cw, ch)) = cut else { return full };
    if cw <= 0 || ch <= 0 {
        return full;
    }
    let x0 = cx.max(0);
    let y0 = cy.max(0);
    let x1 = (cx + cw).min(w);
    let y1 = (cy + ch).min(h);
    if x1 <= x0 || y1 <= y0 {
        return full;
    }
    // (A hole covering the whole host legitimately leaves `out` empty.)
    let mut out = Vec::new();
    for r in [(0, 0, x0, h), (x1, 0, w - x1, h), (x0, 0, x1 - x0, y0), (x0, y1, x1 - x0, h - y1)] {
        if r.2 > 0 && r.3 > 0 {
            out.push(r);
        }
    }
    out
}

#[cfg(target_os = "linux")]
type XDisplay = std::ffi::c_void;
#[cfg(target_os = "linux")]
type XWindow = std::ffi::c_ulong;

#[cfg(target_os = "linux")]
#[repr(C)]
struct XRectangle {
    x: u16,
    y: u16,
    width: u16,
    height: u16,
}

#[cfg(target_os = "linux")]
type FnXOpenDisplay = unsafe extern "C" fn(*const std::ffi::c_char) -> *mut XDisplay;
#[cfg(target_os = "linux")]
type FnXCreateSimpleWindow = unsafe extern "C" fn(*mut XDisplay, XWindow, std::ffi::c_int, std::ffi::c_int, std::ffi::c_uint, std::ffi::c_uint, std::ffi::c_uint, std::ffi::c_ulong, std::ffi::c_ulong) -> XWindow;
#[cfg(target_os = "linux")]
type FnXWindowOp = unsafe extern "C" fn(*mut XDisplay, XWindow) -> std::ffi::c_int;
#[cfg(target_os = "linux")]
type FnXFlush = unsafe extern "C" fn(*mut XDisplay) -> std::ffi::c_int;
#[cfg(target_os = "linux")]
type FnXQueryTree = unsafe extern "C" fn(*mut XDisplay, XWindow, *mut XWindow, *mut XWindow, *mut *mut XWindow, *mut std::ffi::c_uint) -> std::ffi::c_int;
#[cfg(target_os = "linux")]
type FnXGetGeometry = unsafe extern "C" fn(*mut XDisplay, XWindow, *mut XWindow, *mut std::ffi::c_int, *mut std::ffi::c_int, *mut std::ffi::c_uint, *mut std::ffi::c_uint, *mut std::ffi::c_uint) -> std::ffi::c_int;
#[cfg(target_os = "linux")]
type FnXFree = unsafe extern "C" fn(*mut std::ffi::c_void) -> std::ffi::c_int;
#[cfg(target_os = "linux")]
type FnXShapeCombineRectangles = unsafe extern "C" fn(*mut XDisplay, XWindow, std::ffi::c_int, std::ffi::c_int, std::ffi::c_int, *const XRectangle, std::ffi::c_int, std::ffi::c_int, std::ffi::c_int);

/// Swallow every X error: our calls are best-effort (a destroyed parent or
/// host must degrade to the standalone path, never exit the app the way
/// libX11's default error handler does).
#[cfg(target_os = "linux")]
unsafe extern "C" fn x11_error_swallow(_dpy: *mut XDisplay, _event: *mut std::ffi::c_void) -> std::ffi::c_int {
    0
}

#[cfg(target_os = "linux")]
struct X11Conn {
    dpy: *mut XDisplay,
    create_simple_window: FnXCreateSimpleWindow,
    destroy_window: FnXWindowOp,
    move_resize_window: unsafe extern "C" fn(*mut XDisplay, XWindow, std::ffi::c_int, std::ffi::c_int, std::ffi::c_uint, std::ffi::c_uint) -> std::ffi::c_int,
    map_window: FnXWindowOp,
    unmap_window: FnXWindowOp,
    raise_window: FnXWindowOp,
    flush: FnXFlush,
    query_tree: FnXQueryTree,
    get_geometry: FnXGetGeometry,
    free: FnXFree,
    shape_combine_rectangles: Option<FnXShapeCombineRectangles>,
}

// The Display* is only ever touched under the conn mutex (and XInitThreads
// is called at open), which is the serialisation Xlib requires.
#[cfg(target_os = "linux")]
unsafe impl Send for X11Conn {}

#[cfg(target_os = "linux")]
#[link(name = "dl")]
extern "C" {
    fn dlopen(filename: *const std::ffi::c_char, flag: std::ffi::c_int) -> *mut std::ffi::c_void;
    fn dlsym(handle: *mut std::ffi::c_void, symbol: *const std::ffi::c_char) -> *mut std::ffi::c_void;
}

#[cfg(target_os = "linux")]
fn x11_dlopen(names: &[&str]) -> *mut std::ffi::c_void {
    const RTLD_LAZY: std::ffi::c_int = 1;
    for name in names {
        let cname = match std::ffi::CString::new(*name) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let handle = unsafe { dlopen(cname.as_ptr(), RTLD_LAZY) };
        if !handle.is_null() {
            return handle;
        }
    }
    std::ptr::null_mut()
}

#[cfg(target_os = "linux")]
fn x11_dlsym<T>(handle: *mut std::ffi::c_void, name: &str) -> Option<T> {
    if handle.is_null() {
        return None;
    }
    let cname = std::ffi::CString::new(name).ok()?;
    let sym = unsafe { dlsym(handle, cname.as_ptr()) };
    if sym.is_null() {
        None
    } else {
        // SAFETY: the caller names the exact signatures libX11/libXext
        // export for these symbols; a transmuted fn pointer is only ever
        // called with matching arguments under the conn mutex.
        Some(unsafe { std::mem::transmute_copy(&sym) })
    }
}

#[cfg(target_os = "linux")]
impl X11Conn {
    fn open() -> Option<X11Conn> {
        let x11 = x11_dlopen(&["libX11.so.1", "libX11.so"]);
        if x11.is_null() {
            return None;
        }
        type FnXInitThreads = unsafe extern "C" fn() -> std::ffi::c_int;
        type FnXSetErrorHandler = unsafe extern "C" fn(Option<unsafe extern "C" fn(*mut XDisplay, *mut std::ffi::c_void) -> std::ffi::c_int>) -> *mut std::ffi::c_void;
        let init_threads: FnXInitThreads = x11_dlsym(x11, "XInitThreads")?;
        let set_error_handler: FnXSetErrorHandler = x11_dlsym(x11, "XSetErrorHandler")?;
        let open_display: FnXOpenDisplay = x11_dlsym(x11, "XOpenDisplay")?;
        unsafe {
            init_threads();
        }
        let dpy = unsafe { open_display(std::ptr::null()) };
        if dpy.is_null() {
            return None;
        }
        unsafe {
            set_error_handler(Some(x11_error_swallow));
        }
        // Shape extension lives in libXext on older stacks, in libX11 on
        // newer ones; optional either way (see module docs).
        let mut shape = x11_dlsym::<FnXShapeCombineRectangles>(x11, "XShapeCombineRectangles");
        if shape.is_none() {
            let xext = x11_dlopen(&["libXext.so.6", "libXext.so"]);
            shape = x11_dlsym::<FnXShapeCombineRectangles>(xext, "XShapeCombineRectangles");
        }
        Some(X11Conn {
            dpy,
            create_simple_window: x11_dlsym(x11, "XCreateSimpleWindow")?,
            destroy_window: x11_dlsym(x11, "XDestroyWindow")?,
            move_resize_window: x11_dlsym(x11, "XMoveResizeWindow")?,
            map_window: x11_dlsym(x11, "XMapWindow")?,
            unmap_window: x11_dlsym(x11, "XUnmapWindow")?,
            raise_window: x11_dlsym(x11, "XRaiseWindow")?,
            flush: x11_dlsym(x11, "XFlush")?,
            query_tree: x11_dlsym(x11, "XQueryTree")?,
            get_geometry: x11_dlsym(x11, "XGetGeometry")?,
            free: x11_dlsym(x11, "XFree")?,
            shape_combine_rectangles: shape,
        })
    }
}

/// Run `f` on the shared X11 connection (opened lazily). None when libX11
/// or a display is unavailable — callers treat that as "no embedding".
#[cfg(target_os = "linux")]
fn with_x11_conn<R>(f: impl FnOnce(&X11Conn) -> R) -> Option<R> {
    static CONN: std::sync::OnceLock<Mutex<Option<X11Conn>>> = std::sync::OnceLock::new();
    let mutex = CONN.get_or_init(|| Mutex::new(None));
    let mut guard = mutex.lock().ok()?;
    if guard.is_none() {
        *guard = X11Conn::open();
    }
    guard.as_ref().map(f)
}

#[cfg(target_os = "linux")]
fn x11_children_of(c: &X11Conn, win: XWindow) -> Vec<XWindow> {
    let mut root: XWindow = 0;
    let mut parent: XWindow = 0;
    let mut children: *mut XWindow = std::ptr::null_mut();
    let mut n: std::ffi::c_uint = 0;
    let ok = unsafe { (c.query_tree)(c.dpy, win, &mut root, &mut parent, &mut children, &mut n) };
    if ok == 0 || children.is_null() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n as usize {
        out.push(unsafe { *children.add(i) });
    }
    unsafe {
        (c.free)(children as *mut std::ffi::c_void);
    }
    let _ = (root, parent);
    out
}

/// (x, y, w, h) of `win` relative to its parent, for shaping mpv's child.
#[cfg(target_os = "linux")]
fn x11_geometry_of(c: &X11Conn, win: XWindow) -> (i32, i32, u32, u32) {
    let mut root: XWindow = 0;
    let (mut x, mut y) = (0i32, 0i32);
    let (mut w, mut h, mut border) = (0u32, 0u32, 0u32);
    unsafe {
        (c.get_geometry)(c.dpy, win, &mut root, &mut x, &mut y, &mut w, &mut h, &mut border);
    }
    let _ = (root, border);
    (x, y, w, h)
}

/// Apply `rects` (parent coords) as `win`'s bounding shape, translated so
/// (origin_x, origin_y) — win's origin in parent coords — maps to (0,0)
/// and clamped to the window's own size. No-op without libXext.
#[cfg(target_os = "linux")]
fn x11_shape_window(c: &X11Conn, win: XWindow, origin_x: i32, origin_y: i32, win_w: u32, win_h: u32, rects: &[(i32, i32, i32, i32)]) {
    let Some(f) = c.shape_combine_rectangles else { return };
    let mut xr: Vec<XRectangle> = Vec::new();
    for &(rx, ry, rw, rh) in rects {
        let x0 = (rx - origin_x).max(0);
        let y0 = (ry - origin_y).max(0);
        let x1 = (rx - origin_x + rw).min(win_w as i32);
        let y1 = (ry - origin_y + rh).min(win_h as i32);
        if x1 > x0 && y1 > y0 {
            xr.push(XRectangle {
                x: x0 as u16,
                y: y0 as u16,
                width: (x1 - x0) as u16,
                height: (y1 - y0) as u16,
            });
        }
    }
    if xr.is_empty() {
        // Fully clipped away (e.g. popup covers the whole host): shape to
        // nothing so neither host nor mpv child paints there.
        xr.push(XRectangle { x: 0, y: 0, width: 0, height: 0 });
    }
    unsafe {
        // ShapeBounding=0, ShapeSet=0, Unsorted=0.
        f(c.dpy, win, 0, 0, 0, xr.as_ptr(), xr.len() as std::ffi::c_int, 0, 0);
    }
}

#[cfg(target_os = "linux")]
fn ensure_video_host_impl(mgr: &PlayerManager, parent_xid: isize) -> isize {
    if parent_xid == 0 {
        return 0;
    }
    let mut slot = mgr.video_hwnd.lock().unwrap();
    if *slot != 0 {
        // Revalidate like the Windows impl: a destroyed host (parent
        // recreated) must not be handed to mpv as --wid.
        let existing = *slot as XWindow;
        let alive = with_x11_conn(|c| {
            let mut root: XWindow = 0;
            let mut parent: XWindow = 0;
            let mut children: *mut XWindow = std::ptr::null_mut();
            let mut n: std::ffi::c_uint = 0;
            let ok = unsafe { (c.query_tree)(c.dpy, existing, &mut root, &mut parent, &mut children, &mut n) };
            if !children.is_null() {
                unsafe {
                    (c.free)(children as *mut std::ffi::c_void);
                }
            }
            ok != 0
        })
        .unwrap_or(false);
        if alive {
            return *slot;
        }
        *slot = 0;
    }
    let parent = parent_xid as XWindow;
    // 1x1 in the corner, unmapped: the real #player-host rect arrives via
    // player_layout right after spawn and maps/sizes it (Windows parity —
    // never paint a stray box over the app).
    let created = with_x11_conn(|c| unsafe { (c.create_simple_window)(c.dpy, parent, 0, 0, 1, 1, 0, 0, 0) });
    match created {
        Some(w) if w != 0 => {
            *slot = w as isize;
            w as isize
        }
        _ => 0,
    }
}

#[cfg(target_os = "linux")]
fn x11_layout_video_host(slot: &Arc<Mutex<isize>>, bounds: (i32, i32, i32, i32)) {
    let win = *slot.lock().unwrap();
    if win == 0 {
        return;
    }
    let (x, y, w, h) = bounds;
    let _ = with_x11_conn(|c| unsafe {
        // Zero bounds hide the native child (reader closed / host not laid
        // out yet) — same rule as the Windows host.
        if w <= 0 || h <= 0 {
            (c.unmap_window)(c.dpy, win as XWindow);
        } else {
            (c.move_resize_window)(c.dpy, win as XWindow, x, y, w as u32, h as u32);
            // Keep the video above the WebView's child window when the
            // webview re-raises itself on resize.
            (c.raise_window)(c.dpy, win as XWindow);
            (c.map_window)(c.dpy, win as XWindow);
        }
        (c.flush)(c.dpy);
    });
    // A resize/move invalidates the popup cutout's host-local coords:
    // PlayerManager::layout_video_host re-applies it via
    // apply_overlay_cutout after this returns.
}

#[cfg(target_os = "linux")]
fn x11_apply_overlay_cutout(slot: &Arc<Mutex<isize>>, last_bounds: &Arc<Mutex<(i32, i32, i32, i32)>>, cutout: &Arc<Mutex<Option<(i32, i32, i32, i32)>>>) {
    let host_val = *slot.lock().unwrap();
    if host_val == 0 {
        return;
    }
    let (hx, hy, hw, hh) = *last_bounds.lock().unwrap();
    if hw <= 0 || hh <= 0 {
        return;
    }
    // Cutout rects arrive in parent-client coords; shapes are host-local.
    let cut = cutout.lock().unwrap().filter(|c| c.2 > 0 && c.3 > 0).map(|(cx, cy, cw, ch)| (cx - hx, cy - hy, cw, ch));
    let rects = cutout_visible_rects(hw, hh, cut);
    let host = host_val as XWindow;
    let _ = with_x11_conn(|c| unsafe {
        x11_shape_window(c, host, 0, 0, hw as u32, hh as u32, &rects);
        // mpv paints into its own child window filling the host; shape it
        // too (offset by its origin), like the Windows cutout clips the
        // host and every descendant.
        for child in x11_children_of(c, host) {
            let (cx, cy, cw, ch) = x11_geometry_of(c, child);
            x11_shape_window(c, child, cx, cy, cw, ch, &rects);
        }
        (c.flush)(c.dpy);
    });
}

#[cfg(target_os = "linux")]
fn x11_destroy_video_host(slot: &Arc<Mutex<isize>>) {
    let win = {
        let mut guard = slot.lock().unwrap();
        let win = *guard;
        *guard = 0;
        win
    };
    if win != 0 {
        let _ = with_x11_conn(|c| unsafe { (c.destroy_window)(c.dpy, win as XWindow) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_mpv_assets_cover_windows_macos_and_linux() {
        let win = mpv_asset_for("windows", "x86_64").unwrap();
        assert!(win.0.ends_with("-x86_64-pc-windows-msvc.zip"));
        assert_eq!(win.1, MPV_SHA_WIN64);

        let mac_arm = mpv_asset_for("macos", "aarch64").unwrap();
        assert!(mac_arm.0.ends_with("-macos-15-arm.zip"));
        assert_eq!(mac_arm.1, MPV_SHA_MACOS_ARM);

        let mac_intel = mpv_asset_for("macos", "x86_64").unwrap();
        assert!(mac_intel.0.ends_with("-macos-15-intel.zip"));
        assert_eq!(mac_intel.1, MPV_SHA_MACOS_INTEL);

        let linux_x64 = mpv_asset_for("linux", "x86_64").unwrap();
        assert_eq!(linux_x64.0, MPV_LINUX_ASSET_X64);
        assert_eq!(linux_x64.1, MPV_SHA_LINUX_X64);

        let linux_arm = mpv_asset_for("linux", "aarch64").unwrap();
        assert_eq!(linux_arm.0, MPV_LINUX_ASSET_ARM64);
        assert_eq!(linux_arm.1, MPV_SHA_LINUX_ARM64);
    }

    #[test]
    fn ffmpeg_assets_cover_every_mpv_platform() {
        // The Install button is mpv + ffmpeg everywhere: every tuple with
        // a pinned mpv must also have a pinned ffmpeg (kind per package).
        for (os, arch, kind) in [
            ("windows", "x86_64", FfmpegKind::Zip),
            ("linux", "x86_64", FfmpegKind::TarXz),
            ("linux", "aarch64", FfmpegKind::TarXz),
            ("macos", "aarch64", FfmpegKind::GzBinary),
            ("macos", "x86_64", FfmpegKind::GzBinary),
        ] {
            assert!(has_pinned_mpv(os, arch), "{os}/{arch} mpv");
            let (url, sha, k) = ffmpeg_asset_for(os, arch).unwrap_or_else(|| panic!("{os}/{arch} ffmpeg"));
            assert_eq!(k, kind, "{os}/{arch}");
            assert!(url.starts_with("https://"), "{os}/{arch}: {url}");
            assert_eq!(sha.len(), 64, "{os}/{arch}");
            assert!(sha.chars().all(|c| c.is_ascii_hexdigit()), "{os}/{arch}");
        }
        assert!(ffmpeg_asset_for("windows", "aarch64").is_none());
        assert!(ffmpeg_asset_for("freebsd", "x86_64").is_none());
        // Override-URL kind detection (query ignored).
        assert_eq!(ffmpeg_kind_for_url("https://x/ffmpeg.zip?dl=1"), FfmpegKind::Zip);
        assert_eq!(ffmpeg_kind_for_url("https://x/ffmpeg.tar.xz"), FfmpegKind::TarXz);
        assert_eq!(ffmpeg_kind_for_url("https://x/ffmpeg-darwin-arm64.gz#frag"), FfmpegKind::GzBinary);
    }

    #[test]
    fn has_pinned_mpv_matches_the_asset_table() {
        for (os, arch) in [
            ("windows", "x86_64"),
            ("macos", "aarch64"),
            ("macos", "x86_64"),
            ("linux", "x86_64"),
            ("linux", "aarch64"),
        ] {
            assert!(has_pinned_mpv(os, arch), "{os}/{arch} should be installable");
        }
        assert!(!has_pinned_mpv("windows", "aarch64"));
        assert!(!has_pinned_mpv("linux", "arm"));
        assert!(!has_pinned_mpv("freebsd", "x86_64"));
    }

    #[test]
    fn linux_uses_the_appimage_release_and_others_the_mpv_ci_release() {
        let lin = mpv_download_url_for("linux", MPV_LINUX_ASSET_X64);
        assert!(lin.starts_with("https://github.com/pkgforge-dev/mpv-AppImage/releases/download/"));
        assert!(lin.ends_with(MPV_LINUX_ASSET_X64));
        assert!(lin.contains(MPV_LINUX_TAG));

        let win = mpv_download_url_for("windows", "x.zip");
        assert_eq!(
            win,
            "https://github.com/mpv-player/mpv/releases/download/git-release/x.zip"
        );
    }

    #[test]
    fn source_and_install_hints_name_the_right_package_manager() {
        assert!(system_binary_hint("linux", "ffmpeg").contains("apt install ffmpeg"));
        assert!(system_binary_hint("macos", "ffmpeg").contains("brew install ffmpeg"));
        // The Linux player is now a pinned in-app download, not a system
        // requirement, so the Settings copy must say so.
        assert!(player_source_hint().contains("pinned mpv"));
    }

    #[test]
    fn cutout_visible_rects_leave_the_popup_hole() {
        // No cutout: full host visible.
        assert_eq!(cutout_visible_rects(100, 80, None), vec![(0, 0, 100, 80)]);
        // Interior hole: four rects around it, hole excluded.
        let v = cutout_visible_rects(100, 80, Some((10, 20, 30, 40)));
        assert_eq!(v, vec![(0, 0, 10, 80), (40, 0, 60, 80), (10, 0, 30, 20), (10, 60, 30, 20)]);
        // Hole hanging off the top-left corner is clamped to the host.
        let v = cutout_visible_rects(100, 80, Some((-10, -20, 30, 40)));
        assert_eq!(v, vec![(20, 0, 80, 80), (0, 20, 20, 60)]);
        // Hole fully outside or degenerate: full host visible.
        assert_eq!(cutout_visible_rects(100, 80, Some((200, 200, 10, 10))), vec![(0, 0, 100, 80)]);
        assert_eq!(cutout_visible_rects(100, 80, Some((10, 10, 0, 10))), vec![(0, 0, 100, 80)]);
        // Hole covering everything: nothing visible.
        assert!(cutout_visible_rects(100, 80, Some((0, 0, 100, 80))).is_empty());
        // Degenerate host.
        assert!(cutout_visible_rects(0, 80, None).is_empty());
    }

    #[test]
    fn linux_x11_forcing_requires_wayland_plus_xwayland() {
        // Wayland session with XWayland providing DISPLAY: force X11.
        assert!(linux_should_force_x11(None, Some(":0"), Some(":0"), false));
        // Pure Wayland without XWayland: cannot force (no X server).
        assert!(!linux_should_force_x11(None, Some(":0"), None, false));
        // X11 session already: nothing to force.
        assert!(!linux_should_force_x11(None, None, Some(":0"), false));
        // User already chose a backend: respect it.
        assert!(!linux_should_force_x11(Some("wayland"), Some(":0"), Some(":0"), false));
        // Explicit opt-out wins.
        assert!(!linux_should_force_x11(None, Some(":0"), Some(":0"), true));
    }
}

