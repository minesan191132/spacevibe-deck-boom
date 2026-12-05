fn main() {
    // An app manifest makes the crate's own commands subject to capabilities:
    // without it every `#[tauri::command]` is callable from the page. The page
    // gets exactly these three (capabilities/default.json).
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&["deck_invoke", "deck_caption", "deck_pty_ack"]),
    ))
    .expect("failed to run the Tauri build script");
}
