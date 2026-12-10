// Release builds on Windows are GUI apps: no console window opens behind the app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    tachipi_lib::run();
}
