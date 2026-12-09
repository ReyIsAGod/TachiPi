// Release builds on Windows are GUI apps: no console window opens behind the app.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod covers;
mod db;
mod downloads;
mod server;
mod source;
mod backup;
mod trackers;
mod updates;

/// Applies the stored theme preference (system/dark/light) to egui visuals.
pub fn apply_theme(ctx: &egui::Context, pref: &str) {
    match pref {
        "dark" => ctx.set_visuals(egui::Visuals::dark()),
        "light" => ctx.set_visuals(egui::Visuals::light()),
        _ => {}
    }
}

fn main() -> eframe::Result<()> {
    // Without a console, panics would vanish silently; keep them in a file instead.
    std::panic::set_hook(Box::new(|info| {
        let dir = dirs::data_dir().unwrap_or_else(|| ".".into()).join("TachiPi");
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("crash.log"), info.to_string());
    }));
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1200.0, 800.0]).with_title("TachiPi"),
        ..Default::default()
    };
    eframe::run_native("TachiPi", opts, Box::new(|cc| Box::new(app::App::new(cc))))
}
