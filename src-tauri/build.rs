fn main() {
    // An app manifest makes the crate's own commands subject to capabilities:
    // without it every `#[tauri::command]` is callable from the page. The page
    // gets exactly these two (capabilities/default.json).
    tauri_build::try_build(
        tauri_build::Attributes::new().app_manifest(
            tauri_build::AppManifest::new().commands(&["deck_invoke", "deck_caption"]),
        ),
    )
    .expect("failed to run the Tauri build script");
}
