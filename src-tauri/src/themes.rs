//! `themes_list`: the port of `listThemes` in `electron/themes.ts`.
//!
//! The folder `<data>/themes` is the model; this only moves bytes. Parsing
//! stays in the renderer, so a malformed file costs a card, not a host error.

use std::fs;
use std::path::Path;

use serde_json::{json, Value};

/// Same list as `THEME_EXTENSIONS` in `electron/themes.ts`.
const THEME_EXTENSIONS: &[&str] = &["json", "itermcolors", "toml", "conf", "theme", "txt"];
const MAX_FILE_BYTES: u64 = 512 * 1024;
const MAX_FILES: usize = 400;

/// Dotfiles are never themes; an empty extension is (Ghostty's collection).
pub fn is_theme_file_name(name: &str) -> bool {
    if name.starts_with('.') {
        return false;
    }
    let extension = Path::new(name)
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    extension.is_empty() || THEME_EXTENSIONS.contains(&extension.as_str())
}

fn read_if_small(path: &Path) -> Result<String, String> {
    let unreadable = || "the file could not be read".to_string();
    let info = fs::metadata(path).map_err(|_| unreadable())?;
    if !info.is_file() {
        return Err("not a file".into());
    }
    if info.len() > MAX_FILE_BYTES {
        return Err(format!(
            "too large to be a theme (over {} KB)",
            MAX_FILE_BYTES / 1024
        ));
    }
    fs::read_to_string(path).map_err(|_| unreadable())
}

/// `localeCompare` for the names a themes folder holds: case-insensitive
/// first, lowercase before uppercase on a tie.
fn locale_order(left: &str, right: &str) -> std::cmp::Ordering {
    left.to_lowercase()
        .cmp(&right.to_lowercase())
        .then_with(|| right.cmp(left))
}

pub fn list_themes(dir: &Path) -> Value {
    let _ = fs::create_dir_all(dir);
    let Ok(read) = fs::read_dir(dir) else {
        return json!({ "entries": [], "rejected": [] });
    };
    let mut names: Vec<String> = read
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| is_theme_file_name(name))
        .collect();
    names.sort_by(|a, b| locale_order(a, b));
    names.truncate(MAX_FILES);

    let mut entries = Vec::new();
    let mut rejected = Vec::new();
    for name in names {
        match read_if_small(&dir.join(&name)) {
            Ok(content) => entries.push(json!({ "fileName": name, "content": content })),
            Err(reason) => rejected.push(json!({ "fileName": name, "reason": reason })),
        }
    }
    json!({ "entries": entries, "rejected": rejected })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_theme_files_and_explains_the_ones_it_cannot_read() {
        let dir = tempfile::tempdir().unwrap();
        let themes = dir.path().join("themes");
        fs::create_dir(&themes).unwrap();
        fs::write(themes.join("b.json"), "{}").unwrap();
        fs::write(themes.join("Dracula"), "palette = 0=#000000").unwrap();
        fs::write(themes.join("a.toml"), "x").unwrap();
        fs::write(themes.join(".DS_Store"), "x").unwrap();
        fs::write(themes.join("image.png"), "x").unwrap();
        fs::write(themes.join("big.json"), vec![b' '; 512 * 1024 + 1]).unwrap();
        fs::create_dir(themes.join("folder.json")).unwrap();

        assert_eq!(
            list_themes(&themes),
            json!({
                "entries": [
                    { "fileName": "a.toml", "content": "x" },
                    { "fileName": "b.json", "content": "{}" },
                    { "fileName": "Dracula", "content": "palette = 0=#000000" },
                ],
                "rejected": [
                    { "fileName": "big.json", "reason": "too large to be a theme (over 512 KB)" },
                    { "fileName": "folder.json", "reason": "not a file" },
                ],
            })
        );
    }

    #[test]
    fn creates_the_folder_on_first_read() {
        let dir = tempfile::tempdir().unwrap();
        let themes = dir.path().join("themes");
        assert_eq!(
            list_themes(&themes),
            json!({ "entries": [], "rejected": [] })
        );
        assert!(themes.is_dir());
    }
}
