// No console window behind the app in a release build; a debug build keeps it
// so `eprintln!` diagnostics stay visible.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    deck_tauri_lib::run();
}
