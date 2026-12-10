//! TachiPi — Tauri backend. The Rust core (db / source / downloads / server /
//! trackers / backup) is unchanged from the egui build; this file wires it to
//! the web frontend with Tauri commands plus a `tachipi://img` image protocol.

mod backup;
mod commands;
mod covers;
mod db;
mod downloads;
mod logic;
mod models;
mod server;
mod source;
mod state;
mod sync;
mod syncdoc;
mod trackers;
mod updates;

use state::AppState;
use tauri::http::{header, Response};
use tauri::Manager;

pub fn run() {
    // Without a console in release builds, panics would vanish silently; keep them in a file.
    std::panic::set_hook(Box::new(|info| {
        let dir = db::data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("crash.log"), info.to_string());
    }));

    tauri::Builder::default()
        .register_uri_scheme_protocol("tachipi", |ctx, request| {
            let _ = ctx;
            match crate::commands::serve_image(request.uri().to_string()) {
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
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Destroyed = event {
                if let Some(state) = window.try_state::<std::sync::Arc<AppState>>() {
                    state.sync_m.stop();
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
            commands::set_hidden,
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
            commands::set_chapter_progress,
            commands::set_manga_reader,
            commands::clear_manga_reader,
            commands::get_recents,
            commands::get_history,
            commands::get_stats,
            commands::get_hidden,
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
            commands::cancel_download,
            commands::cancel_all_downloads,
            commands::retry_download,
            commands::import_downloaded,
            commands::get_server_status,
            commands::server_install,
            commands::server_start,
            commands::server_stop,
            commands::server_restart,
            commands::get_sync_status,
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
            commands::tracker_search,
            commands::tracker_links,
            commands::tracker_link,
            commands::tracker_unlink,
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
            commands::open_external,
        ])
        .run(tauri::generate_context!())
        .expect("error while running TachiPi");
}
