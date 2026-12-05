//! The one door: every `__deckHost.invoke` arrives here as `(channel, payload)`.
//!
//! The channel set is closed (`channels::INVOKABLE`), payloads stay flat with
//! the keys the `electron/` handlers destructure (R6), and a channel this host
//! has not ported yet rejects with its name instead of pretending to succeed.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use crate::channels;
use crate::store::{self, StoreRegistry};
use crate::{env, settings, themes};

/// `Ok(None)` is the renderer's `undefined` (a handler that returns nothing, a
/// missing store key); `Ok(Some(Value::Null))` is a real `null`.
pub type Reply = Result<Option<Value>, String>;

/// Events to one window, by label. Implemented over the app handle in
/// `lib.rs` and by a recorder in tests.
pub trait Emit: Send + Sync {
    fn labels(&self) -> Vec<String>;
    /// False when no live window has that label.
    fn emit_to(&self, label: &str, event: &str, payload: &Value) -> bool;
    /// One `pty:output`. `bytes` is what the page acknowledges once it has
    /// taken it.
    fn emit_output(&self, label: &str, payload: &Value, _bytes: usize) -> bool {
        self.emit_to(label, "pty:output", payload)
    }
}

/// The script that hands one event to a page. Every argument is serialized
/// JSON, so nothing a terminal prints can become code. `ack` is the byte count
/// `bridge.js` acknowledges after delivering a `pty:output`.
pub fn emit_script(event: &str, payload: &Value, ack: Option<usize>) -> String {
    let mut arguments = format!("{},{payload}", Value::from(event));
    if let Some(bytes) = ack {
        arguments.push(',');
        arguments.push_str(&Value::from(bytes).to_string());
    }
    // Legal in JSON, but line ends to a JavaScript older than ES2019. They
    // only occur inside strings, where the escape means the same.
    let arguments = arguments
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    format!("window.__deckHostEmit&&window.__deckHostEmit({arguments})")
}

/// Host state shared by every window.
pub struct Deck {
    pub data_dir: PathBuf,
    pub stores: StoreRegistry,
    pub is_development: bool,
    /// The GUI zoom in force per window; WebView2 has no getter Tauri exposes.
    pub zoom: Mutex<HashMap<String, f64>>,
}

impl Deck {
    pub fn new(data_dir: PathBuf, is_development: bool) -> Self {
        Self {
            stores: StoreRegistry::new(data_dir.clone()),
            data_dir,
            is_development,
            zoom: Mutex::new(HashMap::new()),
        }
    }
}

pub fn unknown_channel(channel: &str) -> String {
    format!("Deck: refused an unknown host channel \"{channel}\"")
}

pub fn unported_channel(channel: &str) -> String {
    format!("Deck: channel \"{channel}\" is not ported yet")
}

/// Unknown before unported: a name outside the table is refused whatever it is.
pub fn gate(channel: &str) -> Result<(), String> {
    if !channels::is_invokable(channel) {
        return Err(unknown_channel(channel));
    }
    if !channels::is_ported(channel) {
        return Err(unported_channel(channel));
    }
    Ok(())
}

/// Broadcast, as `emitTo` over every window in `electron/main.ts`.
pub fn broadcast(emit: &dyn Emit, event: &str, payload: &Value) {
    for label in emit.labels() {
        emit.emit_to(&label, event, payload);
    }
}

/// The channels that need no window handle or OS service. `None` means the
/// channel is not one of them.
pub fn route_core(
    deck: &Deck,
    emit: &Arc<dyn Emit>,
    window_label: &str,
    channel: &str,
    payload: &Value,
) -> Option<Reply> {
    let reply = match channel {
        "store_load" => {
            let file = payload.get("file").cloned().unwrap_or(Value::Null);
            let emit = emit.clone();
            // Broadcast, not a reply to the window that loaded first: that one
            // may be closed while others keep working (`register-store.ts`).
            let on_write_failed: store::WriteFailed = Arc::new(move || {
                broadcast(
                    emit.as_ref(),
                    "store:write-failed",
                    &json!({ "file": file }),
                );
            });
            store::store_load(&deck.stores, payload, on_write_failed).map(Some)
        }
        "store_get" => store::store_get(&deck.stores, payload),
        "store_set" => store::store_set(&deck.stores, payload).map(|()| None),
        "store_delete" => store::store_delete(&deck.stores, payload).map(|()| None),
        "store_save" => store::store_save(&deck.stores, payload).map(|()| None),
        "apply_settings_patch" => {
            let patch = payload.get("patch").cloned().unwrap_or(Value::Null);
            settings::apply_settings_patch(&deck.stores, &patch).map(|merged| {
                // EVERY window, sender included: the broadcast is the one
                // authoritative path (`settings-ipc.ts`).
                broadcast(emit.as_ref(), "settings:merged", &merged);
                Some(merged)
            })
        }
        "window_label" => Ok(Some(json!(window_label))),
        // Pane adoption arrives with multiple windows (A5); until then every
        // window boots normally.
        "window_boot_mode" => Ok(Some(json!({ "kind": "normal" }))),
        "themes_list" => Ok(Some(themes::list_themes(&deck.data_dir.join("themes")))),
        "desktop_environment" => Ok(Some(env::desktop_environment(deck.is_development))),
        _ => return None,
    };
    Some(reply)
}

/// Route one renderer call. `window_label` is the label of the window that
/// sent it, which every window-scoped channel acts on.
pub fn dispatch<R: Runtime>(
    app: &AppHandle<R>,
    window_label: &str,
    channel: &str,
    payload: Value,
) -> Reply {
    gate(channel)?;
    let deck = app.state::<Deck>();
    let emit: Arc<dyn Emit> = Arc::new(AppEmitter(app.clone()));
    if let Some(reply) = route_core(&deck, &emit, window_label, channel, &payload) {
        return reply;
    }
    route_app(app, &deck, window_label, channel, &payload)
}

/// Events to one window through `eval`, received by `__deckHostEmit` in
/// `bridge.js`. Not Tauri's event system: that would need the `core:event`
/// permissions on the page, and its `listen` is asynchronous where the
/// bridge's must not be.
pub struct AppEmitter<R: Runtime>(pub AppHandle<R>);

impl<R: Runtime> Emit for AppEmitter<R> {
    fn labels(&self) -> Vec<String> {
        self.0.webview_windows().into_keys().collect()
    }

    fn emit_to(&self, label: &str, event: &str, payload: &Value) -> bool {
        self.eval(label, event, payload, None)
    }

    fn emit_output(&self, label: &str, payload: &Value, bytes: usize) -> bool {
        self.eval(label, "pty:output", payload, Some(bytes))
    }
}

impl<R: Runtime> AppEmitter<R> {
    fn eval(&self, label: &str, event: &str, payload: &Value, ack: Option<usize>) -> bool {
        debug_assert!(
            channels::is_event(event),
            "{event} is not an Electron event"
        );
        let Some(window) = self.0.get_webview_window(label) else {
            return false;
        };
        window.eval(emit_script(event, payload, ack)).is_ok()
    }
}

/// `#rrggbb` and nothing else, as `isOverlayColor` in `window-options.ts`.
pub fn is_overlay_color(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| {
        text.len() == 7
            && text.starts_with('#')
            && text[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

/// `GUI_ZOOM_STEPS` of `src/lib/gui-zoom.ts`.
const GUI_ZOOM_STEPS: &[f64] = &[0.85, 0.9, 1.0, 1.1, 1.25];

/// Schemes Deck hands to the OS (`register-shell.ts`).
const OPENABLE_SCHEMES: &[&str] = &["http", "https", "mailto", "tel"];

fn optional_text(payload: &Value, key: &str) -> Option<String> {
    payload.get(key).and_then(Value::as_str).map(str::to_string)
}

fn dialog_kind(payload: &Value) -> MessageDialogKind {
    match payload.get("kind").and_then(Value::as_str) {
        Some("warning") => MessageDialogKind::Warning,
        Some("error") => MessageDialogKind::Error,
        _ => MessageDialogKind::Info,
    }
}

/// The channels that need a window or an OS service.
fn route_app<R: Runtime>(
    app: &AppHandle<R>,
    deck: &Deck,
    window_label: &str,
    channel: &str,
    payload: &Value,
) -> Reply {
    let window = app.get_webview_window(window_label);
    match channel {
        "app_version" => Ok(Some(json!(app.package_info().version.to_string()))),
        "window_close" => {
            if let Some(window) = window {
                window.close().map_err(|e| e.to_string())?;
            }
            Ok(None)
        }
        "window_toggle_maximize" => {
            if let Some(window) = window {
                let maximized = window.is_maximized().map_err(|e| e.to_string())?;
                if maximized {
                    window.unmaximize().map_err(|e| e.to_string())?;
                } else {
                    window.maximize().map_err(|e| e.to_string())?;
                }
            }
            Ok(None)
        }
        "window_set_title_bar_overlay" => {
            let color = payload.get("color");
            let symbol = payload.get("symbolColor");
            if !is_overlay_color(color) || !is_overlay_color(symbol) {
                static LOGGED: std::sync::Once = std::sync::Once::new();
                LOGGED.call_once(|| {
                    eprintln!(
                        "Deck: ignored a title bar overlay that is not a #rrggbb colour pair"
                    );
                });
                return Ok(None);
            }
            if let (Some(window), Some(color), Some(symbol)) = (window, color, symbol) {
                // The caption buttons are drawn by `bridge.js` (this window has
                // no native frame), so the colours go to the page.
                let script = format!(
                    "window.__deckHostCaption&&window.__deckHostCaption.colors({color},{symbol})"
                );
                window.eval(script).map_err(|e| e.to_string())?;
            }
            Ok(None)
        }
        "window_set_gui_zoom" => {
            let Some(window) = window else {
                return Ok(Some(Value::Null));
            };
            let mut zoom = deck.zoom.lock().unwrap_or_else(|p| p.into_inner());
            // Untrusted: only a step is applied; anything else keeps the zoom.
            if let Some(factor) = payload.get("factor").and_then(Value::as_f64) {
                if GUI_ZOOM_STEPS.contains(&factor) {
                    window.set_zoom(factor).map_err(|e| e.to_string())?;
                    zoom.insert(window_label.to_string(), factor);
                }
            }
            Ok(Some(json!(zoom.get(window_label).copied().unwrap_or(1.0))))
        }
        "clipboard_read_text" => {
            let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
            // An empty or non-text clipboard reads as "", as Electron's does.
            Ok(Some(json!(clipboard.get_text().unwrap_or_default())))
        }
        "clipboard_write_text" => {
            let text = js_text(payload.get("text"));
            let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
            clipboard.set_text(text).map_err(|e| e.to_string())?;
            Ok(None)
        }
        "shell_open_url" => {
            let raw = js_text(payload.get("url"));
            let parsed =
                tauri::Url::parse(&raw).map_err(|_| "That link is not a valid URL.".to_string())?;
            if !OPENABLE_SCHEMES.contains(&parsed.scheme()) {
                return Err(format!("Deck will not open {}: links.", parsed.scheme()));
            }
            tauri_plugin_opener::open_url(parsed.as_str(), None::<&str>)
                .map_err(|e| e.to_string())?;
            Ok(None)
        }
        "dialog_ask" | "dialog_message" => {
            let message = js_text(payload.get("message"));
            let mut dialog = app.dialog().message(message).kind(dialog_kind(payload));
            if let Some(title) = optional_text(payload, "title") {
                dialog = dialog.title(title);
            }
            if let Some(window) = &window {
                dialog = dialog.parent(window);
            }
            if channel == "dialog_message" {
                dialog
                    .buttons(MessageDialogButtons::OkCustom("OK".into()))
                    .blocking_show();
                return Ok(None);
            }
            let ok = optional_text(payload, "okLabel").unwrap_or_else(|| "OK".into());
            let cancel = optional_text(payload, "cancelLabel").unwrap_or_else(|| "Cancel".into());
            let accepted = dialog
                .buttons(MessageDialogButtons::OkCancelCustom(ok, cancel))
                .blocking_show();
            Ok(Some(json!(accepted)))
        }
        "dialog_open" => {
            let mut picker = app.dialog().file();
            if let Some(title) = optional_text(payload, "title") {
                picker = picker.set_title(title);
            }
            if let Some(Value::Array(filters)) = payload.get("filters") {
                for filter in filters {
                    let name = js_text(filter.get("name"));
                    let extensions: Vec<String> = filter
                        .get("extensions")
                        .and_then(Value::as_array)
                        .map(|list| list.iter().map(|e| js_text(Some(e))).collect())
                        .unwrap_or_default();
                    let extensions: Vec<&str> = extensions.iter().map(String::as_str).collect();
                    picker = picker.add_filter(name, &extensions);
                }
            }
            if let Some(window) = &window {
                picker = picker.set_parent(window);
            }
            let directory = payload.get("directory") == Some(&Value::Bool(true));
            let multiple = payload.get("multiple") == Some(&Value::Bool(true));
            // Electron answers the first path even for a multiple pick. A
            // picked folder is not yet granted as a workspace root: grants
            // arrive with the explorer (A4).
            let first = if directory {
                picker.blocking_pick_folder()
            } else if multiple {
                picker
                    .blocking_pick_files()
                    .and_then(|paths| paths.into_iter().next())
            } else {
                picker.blocking_pick_file()
            };
            Ok(Some(
                first.map_or(Value::Null, |path| json!(path.to_string())),
            ))
        }
        _ => Err(unported_channel(channel)),
    }
}

/// `String(value)` for a text payload field.
fn js_text(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorder {
        labels: Vec<String>,
        sent: Mutex<Vec<(String, String, Value)>>,
    }

    impl Emit for Recorder {
        fn labels(&self) -> Vec<String> {
            self.labels.clone()
        }
        fn emit_to(&self, label: &str, event: &str, payload: &Value) -> bool {
            assert!(
                channels::is_event(event),
                "{event} is not an Electron event"
            );
            self.sent
                .lock()
                .unwrap()
                .push((label.into(), event.into(), payload.clone()));
            true
        }
    }

    fn setup(labels: &[&str]) -> (tempfile::TempDir, Deck, Arc<Recorder>) {
        let dir = tempfile::tempdir().unwrap();
        let deck = Deck::new(dir.path().to_path_buf(), false);
        let recorder = Arc::new(Recorder {
            labels: labels.iter().map(|l| l.to_string()).collect(),
            ..Recorder::default()
        });
        (dir, deck, recorder)
    }

    fn call(deck: &Deck, emit: &Arc<Recorder>, channel: &str, payload: Value) -> Reply {
        gate(channel)?;
        let emit: Arc<dyn Emit> = emit.clone();
        route_core(deck, &emit, "main", channel, &payload).expect("a core channel")
    }

    #[test]
    fn a_script_carries_hostile_text_only_as_data() {
        for hostile in [
            "\"),alert(1)//",
            "\\\"),alert(1)//",
            "nul\0byte",
            "line\u{2028}and\u{2029}paragraph",
            "</script><script>alert(1)</script>",
            "`${alert(1)}`",
            "\r\n\u{1b}]0;t\u{7}",
        ] {
            let payload = json!({ "id": 1, "data": hostile });
            let script = emit_script("pty:output", &payload, Some(12));
            let arguments = script
                .strip_prefix("window.__deckHostEmit&&window.__deckHostEmit(")
                .and_then(|rest| rest.strip_suffix(')'))
                .expect(&script);
            // The whole argument list is JSON, so nothing in it is code.
            let parsed: Value = serde_json::from_str(&format!("[{arguments}]")).unwrap();
            assert_eq!(parsed, json!(["pty:output", payload, 12]));
            // Line separators end a line in older JavaScript string literals.
            assert!(!script.contains(['\u{2028}', '\u{2029}', '\0', '\n', '\r']));
        }
        assert_eq!(
            emit_script("pty:exit", &json!({ "id": 2 }), None),
            "window.__deckHostEmit&&window.__deckHostEmit(\"pty:exit\",{\"id\":2})"
        );
    }

    #[test]
    fn an_unknown_channel_is_refused_by_name() {
        assert_eq!(
            gate("read_any_file").unwrap_err(),
            "Deck: refused an unknown host channel \"read_any_file\""
        );
        assert_eq!(
            gate("grant_dropped_workspace").unwrap_err(),
            "Deck: refused an unknown host channel \"grant_dropped_workspace\""
        );
    }

    #[test]
    fn an_unported_channel_rejects_by_name() {
        assert_eq!(
            gate("detect_agents").unwrap_err(),
            "Deck: channel \"detect_agents\" is not ported yet"
        );
        for channel in channels::INVOKABLE {
            assert_eq!(gate(channel).is_ok(), channels::is_ported(channel));
        }
    }

    #[test]
    fn every_ported_core_channel_is_routed() {
        let (_dir, deck, emit) = setup(&["main"]);
        let dynamic: Arc<dyn Emit> = emit.clone();
        for channel in [
            "store_get",
            "window_label",
            "window_boot_mode",
            "themes_list",
            "desktop_environment",
        ] {
            let payload = json!({ "file": "settings.json", "key": "settings" });
            assert!(route_core(&deck, &dynamic, "main", channel, &payload).is_some());
        }
        assert!(route_core(&deck, &dynamic, "main", "spawn_shell", &json!({})).is_none());
    }

    #[test]
    fn only_an_rrggbb_pair_reaches_the_caption_buttons() {
        for good in ["#0a0a0a", "#CBCBCB"] {
            assert!(is_overlay_color(Some(&json!(good))), "{good}");
        }
        for bad in [
            json!("#0a0a0aff"),
            json!("0a0a0a"),
            json!("#0a0a0g"),
            json!("red"),
            json!("#0a0a0\")"),
            json!(10),
            Value::Null,
        ] {
            assert!(!is_overlay_color(Some(&bad)), "{bad}");
        }
        assert!(!is_overlay_color(None));
    }

    #[test]
    fn boot_answers_have_the_electron_shape() {
        let (_dir, deck, emit) = setup(&["main"]);
        assert_eq!(
            call(&deck, &emit, "window_label", json!({})),
            Ok(Some(json!("main")))
        );
        assert_eq!(
            call(&deck, &emit, "window_boot_mode", json!({})),
            Ok(Some(json!({ "kind": "normal" })))
        );
        assert_eq!(
            call(&deck, &emit, "themes_list", json!({})),
            Ok(Some(json!({ "entries": [], "rejected": [] })))
        );
        assert!(deck.data_dir.join("themes").is_dir());
    }

    #[test]
    fn the_store_round_trips_through_dispatch() {
        let (dir, deck, emit) = setup(&["main"]);
        assert_eq!(
            call(
                &deck,
                &emit,
                "store_load",
                json!({ "file": "workspaces.json", "defaults": { "workspaces": [] }, "autoSave": 0 })
            ),
            Ok(Some(json!({ "state": "ready", "fresh": true })))
        );
        let get = json!({ "file": "workspaces.json", "key": "cloneParent" });
        assert_eq!(call(&deck, &emit, "store_get", get.clone()), Ok(None));
        assert_eq!(
            call(
                &deck,
                &emit,
                "store_set",
                json!({ "file": "workspaces.json", "key": "cloneParent", "value": null })
            ),
            Ok(None)
        );
        // A stored null is a null, not a missing key.
        assert_eq!(call(&deck, &emit, "store_get", get), Ok(Some(Value::Null)));
        assert_eq!(
            call(
                &deck,
                &emit,
                "store_delete",
                json!({ "file": "workspaces.json", "key": "cloneParent" })
            ),
            Ok(None)
        );
        assert_eq!(
            call(
                &deck,
                &emit,
                "store_save",
                json!({ "file": "workspaces.json" })
            ),
            Ok(None)
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("workspaces.json")).unwrap(),
            "{\n  \"workspaces\": []\n}"
        );
        assert!(emit.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn a_failed_store_write_is_broadcast_to_every_window() {
        let (dir, deck, emit) = setup(&["main", "deck-1"]);
        call(
            &deck,
            &emit,
            "store_load",
            json!({ "file": "logo.json", "defaults": {}, "autoSave": 0 }),
        )
        .unwrap();
        std::fs::create_dir(dir.path().join("logo.json")).unwrap();
        call(
            &deck,
            &emit,
            "store_set",
            json!({ "file": "logo.json", "key": "logo", "value": 1 }),
        )
        .unwrap();
        // The write runs on the store's writer thread; wait for its report.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while emit.sent.lock().unwrap().len() < 2 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            *emit.sent.lock().unwrap(),
            vec![
                (
                    "main".into(),
                    "store:write-failed".into(),
                    json!({ "file": "logo.json" })
                ),
                (
                    "deck-1".into(),
                    "store:write-failed".into(),
                    json!({ "file": "logo.json" })
                ),
            ]
        );
    }

    #[test]
    fn a_settings_patch_is_merged_saved_and_broadcast_to_every_window() {
        let (dir, deck, emit) = setup(&["main", "deck-1"]);
        call(
            &deck,
            &emit,
            "store_load",
            json!({ "file": "settings.json", "defaults": { "settings": { "fontSize": 13 } }, "autoSave": 0 }),
        )
        .unwrap();
        let merged = json!({ "fontSize": 15 });
        assert_eq!(
            call(
                &deck,
                &emit,
                "apply_settings_patch",
                json!({ "patch": { "fontSize": 15, "browserWidth": 9 } })
            ),
            Ok(Some(merged.clone()))
        );
        assert_eq!(
            *emit.sent.lock().unwrap(),
            vec![
                ("main".into(), "settings:merged".into(), merged.clone()),
                ("deck-1".into(), "settings:merged".into(), merged.clone()),
            ]
        );
        // The renderer's own store view sees the merge too.
        assert_eq!(
            call(
                &deck,
                &emit,
                "store_get",
                json!({ "file": "settings.json", "key": "settings" })
            ),
            Ok(Some(merged))
        );
        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(written, json!({ "settings": { "fontSize": 15 } }));
    }

    #[test]
    fn a_refused_settings_patch_broadcasts_nothing_and_keeps_the_bytes() {
        let (dir, deck, emit) = setup(&["main"]);
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{ \"settings\": {").unwrap();
        assert_eq!(
            call(
                &deck,
                &emit,
                "store_load",
                json!({ "file": "settings.json", "defaults": { "settings": {} }, "autoSave": 0 })
            ),
            Ok(Some(json!({ "state": "unreadable", "fresh": false })))
        );
        assert_eq!(
            call(
                &deck,
                &emit,
                "apply_settings_patch",
                json!({ "patch": { "fontSize": 15 } })
            ),
            Err("Stored settings are malformed; write blocked".into())
        );
        assert!(emit.sent.lock().unwrap().is_empty());
        deck.stores.save_all();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ \"settings\": {");
    }
}
