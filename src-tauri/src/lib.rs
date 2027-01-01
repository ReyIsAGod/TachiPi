//! TachiPi — Tauri backend. The Rust core (db / source / downloads / server /
//! trackers / backup) is unchanged from the egui build; this file wires it to
//! the web frontend with Tauri commands plus a `tachipi://img` image protocol.

// The settings DTO's json! literal sits right at the default expansion
// recursion limit; one more field pushes it over.
#![recursion_limit = "256"]

mod backup;
mod cast;
mod commands;
mod covers;
mod db;
mod downloads;
mod hls;
mod lnserver;
mod logic;
mod models;
mod noveltext;
mod player;
mod server;
mod sha256;
mod source;
mod state;
mod sync;
mod syncdoc;
mod trackers;
mod updates;
mod webview;

use state::AppState;
use tauri::http::{header, Response};
use tauri::Manager;

pub fn run() {
    // Linux playback is a <video> element (GStreamer via WebKitGTK), so no
    // display-backend forcing is needed: Wayland and X11 both work as-is.
    // Without a console in release builds, panics would vanish silently; keep them in a file.
    std::panic::set_hook(Box::new(|info| {
        let dir = db::data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("crash.log"), info.to_string());
    }));

    tauri::Builder::default()
        .register_uri_scheme_protocol("tachipi", |ctx, request| {
            let st = ctx.app_handle().try_state::<std::sync::Arc<AppState>>();
            let st_ref = st.as_deref().map(|a| &**a);
            match crate::commands::serve_image(request.uri().to_string(), st_ref) {
                Ok((bytes, mime)) => {
                    let len = bytes.len().to_string();
                    Response::builder()
                        .header(header::CONTENT_TYPE, mime)
                        .header(header::CONTENT_LENGTH, len)
                        .header(header::CACHE_CONTROL, "public, max-age=86400")
                        .header("Access-Control-Allow-Origin", "*")
                        .body(bytes)
                        .unwrap_or_else(|_| Response::new(Vec::new()))
                }
                Err(_) => {
                    Response::builder()
                        .status(404)
                        .body(Vec::new())
                        .unwrap_or_else(|_| Response::new(Vec::new()))
                }
            }
        })
        .setup(|app| {
            let state = AppState::new(app.handle().clone());
            app.manage(state);
            // Apply the maximized frame extension right away too: the
            // initial Resized event predates the handler below.
            #[cfg(windows)]
            if let Some(w) = app.get_webview_window("main") {
                if let Ok(hwnd) = w.hwnd() {
                    let maxed = w.is_maximized().unwrap_or(false)
                        || w.is_fullscreen().unwrap_or(false);
                    sync_resize_borders(hwnd, maxed);
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // A per-source WebView closing: capture its cookies into the
            // shared store while the window still exists (off-thread —
            // WebView2 cookie reads deadlock on the main thread).
            if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                crate::webview::on_close_requested(window.app_handle(), window.label());
            }
            #[cfg(windows)]
            if let tauri::WindowEvent::Resized(_) = event {
                // Keep wry's resize-border overlay hidden while maximized
                // (see sync_resize_borders) so the top rows reach the
                // WebView instead of hit-testing as the resize border.
                if let Ok(hwnd) = window.hwnd() {
                    let maxed = window.is_maximized().unwrap_or(false)
                        || window.is_fullscreen().unwrap_or(false);
                    sync_resize_borders(hwnd, maxed);
                }
            }
            if let tauri::WindowEvent::Destroyed = event {
                if let Some(state) = window.try_state::<std::sync::Arc<AppState>>() {
                    state.sync_m.stop();
                    state.ln_srv.stop();
                    state.player.stop_process();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::app_meta,
            commands::get_library,
            commands::get_categories,
            commands::create_category,
            commands::rename_category,
            commands::delete_category,
            commands::move_category,
            commands::set_library_order,
            commands::get_manga,
            commands::open_entry,
            commands::refresh_manga,
            commands::set_favorite,
            commands::remove_from_library,
            commands::set_manga_category,
            commands::set_manga_auto_download,
            commands::set_manga_audio_pref,
            commands::set_manga_quality_pref,
            commands::set_hidden,
            commands::set_source_hidden,
            commands::mark_all_read,
            commands::get_chapters,
            commands::fetch_chapters,
            commands::mark_chapter_read,
            commands::mark_previous,
            commands::set_chapter_bookmark,
            commands::queue_chapter_download,
            commands::delete_chapter_download,
            commands::bulk_download,
            commands::get_reader_pages,
            commands::get_novel_chapter,
            commands::get_episode_streams,
            commands::get_hoster_videos,
            commands::set_episode_progress,
            commands::set_novel_reader,
            commands::set_chapter_progress,
            commands::set_manga_reader,
            commands::clear_manga_reader,
            commands::ln_server_install,
            commands::ln_server_start,
            commands::ln_server_stop,
            commands::ln_server_restart,
            commands::ln_list_repositories,
            commands::ln_add_repository,
            commands::ln_remove_repository,
            commands::ln_set_repository_enabled,
            commands::ln_list_available_plugins,
            commands::ln_install_plugin,
            commands::ln_update_plugin,
            commands::ln_uninstall_plugin,
            commands::anime_list_repositories,
            commands::anime_add_repository,
            commands::anime_remove_repository,
            commands::anime_set_repository_enabled,
            commands::anime_list_available_extensions,
            commands::anime_install_extension,
            commands::anime_update_extension,
            commands::anime_uninstall_extension,
            commands::get_engine_status,
            commands::set_engine_webview,
            commands::uninstall_source,
            commands::player_install,
            commands::player_open,
            commands::player_pause,
            commands::player_seek,
            commands::player_set_volume,
            commands::player_set_track,
            commands::player_set_speed,
            commands::player_toggle_fullscreen,
            commands::player_thumbnail,
            commands::window_toggle_fullscreen,
            commands::player_stop,
            commands::player_layout,
            commands::player_overlay_cutout,
            commands::get_recents,
            commands::get_history,
            commands::recents_dismiss,
            commands::get_stats,
            commands::hidden_status,
            commands::set_hidden_pin,
            commands::verify_hidden_pin,
            commands::lock_hidden,
            commands::clear_hidden_pin,
            commands::update_library,
            commands::refresh_library_meta,
            commands::list_sources,
            commands::browse_listing,
            commands::global_search,
            commands::list_extensions,
            commands::extension_action,
            commands::list_stores,
            commands::add_store,
            commands::remove_store,
            commands::get_downloads,
            commands::set_downloads_paused,
            commands::cast_start,
            commands::cast_stop,
            commands::cast_status,
            commands::cast_set_fps,
            commands::cast_discover,
            commands::cast_to_device,
            commands::cancel_download,
            commands::cancel_all_downloads,
            commands::retry_download,
            commands::pause_download,
            commands::resume_download,
            commands::reorder_downloads,
            commands::import_downloaded,
            commands::server_install,
            commands::server_update,
            commands::server_start,
            commands::server_stop,
            commands::server_restart,
            commands::sync_install,
            commands::sync_start,
            commands::sync_stop,
            commands::sync_restart,
            commands::sync_set_scope,
            commands::sync_set_share_files,
            commands::sync_add_device,
            commands::sync_remove_device,
            commands::get_settings,
            commands::set_setting,
            commands::save_nav_settings,
            commands::tracker_whoami,
            commands::migrate_search,
            commands::migrate_series,
            commands::pick_folder,
            commands::pick_file,
            commands::save_file,
            commands::export_backup,
            commands::restore_backup,
            commands::clear_cover_cache,
            commands::check_for_updates,
            commands::download_and_install_update,
            commands::open_external,
            commands::open_source_webview,
            commands::set_source_webview_site,
        ])
        .run(tauri::generate_context!())
        .expect("error while running TachiPi");
}

/// Wry's TAURI_DRAG_RESIZE_BORDERS overlay window owns edge hit-testing
/// for frameless resizing — including a few top rows even when maximized,
/// where they show the resize cursor and swallow clicks (the close
/// button's top edge felt dead). While maximized/fullscreen there is
/// nothing to resize, so hide the overlay and let hits fall through to
/// the WebView; show it again when windowed.
#[cfg(windows)]
fn sync_resize_borders(hwnd: windows::Win32::Foundation::HWND, maxed: bool) {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let class: Vec<u16> = "TAURI_DRAG_RESIZE_BORDERS\0".encode_utf16().collect();
    let border = unsafe { FindWindowExW(Some(hwnd), None, windows::core::PCWSTR(class.as_ptr()), None) };
    if let Ok(b) = border {
        if !b.0.is_null() {
            let _ = unsafe { ShowWindow(b, if maxed { SW_HIDE } else { SW_SHOWNOACTIVATE }) };
        }
    }
}
