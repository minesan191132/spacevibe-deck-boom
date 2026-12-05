//! Where this host keeps its data, and the `desktop_environment` answer.
//!
//! Until cutover the Rust host never shares a directory with the Electron app:
//! everything, the WebView2 profile included, lives under `%APPDATA%/Deck Tauri`.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub const DATA_DIR_NAME: &str = "Deck Tauri";

/// The owner's real data: the Electron app's `userData` and the old Tauri
/// host's product name. This host must never resolve a path inside either.
pub const FOREIGN_DATA_DIRS: &[&str] = &["Deck Electron", "SpaceVibe Deck"];

/// `%APPDATA%/Deck Tauri`, refusing anything that would land in foreign data.
pub fn data_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| {
            "Deck: APPDATA is not set; refusing to guess a data directory".to_string()
        })?;
    data_dir_under(&base)
}

pub fn data_dir_under(base: &Path) -> Result<PathBuf, String> {
    let dir = base.join(DATA_DIR_NAME);
    let foreign = dir.components().any(|part| {
        let part = part.as_os_str().to_string_lossy();
        FOREIGN_DATA_DIRS
            .iter()
            .any(|name| part.eq_ignore_ascii_case(name))
    });
    if foreign {
        return Err(format!(
            "Deck: refusing a data directory inside another app's data: {}",
            dir.display()
        ));
    }
    Ok(dir)
}

/// The WebView2 user data folder, inside this host's own directory rather than
/// the `%LOCALAPPDATA%/<identifier>` default.
pub fn webview_data_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("EBWebView")
}

fn home_dir() -> String {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var(key).unwrap_or_default()
}

/// The build number ConPTY behaviour depends on, as Electron reads it from
/// `os.release()`.
#[cfg(windows)]
fn windows_build() -> Option<u32> {
    let build = windows_version::OsVersion::current().build;
    (build > 0).then_some(build)
}

/// The reply `register-services.ts` gives. `homeDir` is the wire key, and
/// `windowsBuild` appears only on Windows.
pub fn desktop_environment(is_development: bool) -> Value {
    #[cfg(windows)]
    {
        let mut reply = json!({
            "isDevelopment": is_development,
            "platform": "windows",
            "homeDir": home_dir(),
        });
        if let Some(build) = windows_build() {
            reply["windowsBuild"] = json!(build);
        }
        reply
    }
    #[cfg(target_os = "macos")]
    {
        json!({ "isDevelopment": is_development, "platform": "macos", "homeDir": home_dir() })
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        json!({ "isDevelopment": is_development, "platform": "unsupported", "homeDir": "" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_data_directory_is_deck_tauri_under_appdata() {
        let base = Path::new(r"C:\Users\someone\AppData\Roaming");
        assert_eq!(data_dir_under(base).unwrap(), base.join("Deck Tauri"));
        let dir = data_dir().unwrap();
        assert_eq!(dir.file_name().unwrap(), "Deck Tauri");
        assert_eq!(webview_data_dir(&dir), dir.join("EBWebView"));
    }

    #[test]
    fn a_foreign_data_directory_is_refused() {
        for base in [
            r"C:\x\Deck Electron",
            r"C:\x\SpaceVibe Deck\y",
            r"C:\x\deck electron",
        ] {
            assert!(data_dir_under(Path::new(base)).is_err(), "{base}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn desktop_environment_has_the_electron_shape_on_windows() {
        let reply = desktop_environment(true);
        assert_eq!(reply["platform"], "windows");
        assert_eq!(reply["isDevelopment"], true);
        let home = reply["homeDir"].as_str().unwrap();
        assert!(home.len() > 3 && home.as_bytes()[1] == b':', "{home}");
        assert!(reply["windowsBuild"].as_u64().unwrap() > 10_000);
        assert_eq!(reply.as_object().unwrap().len(), 4);
    }
}
