//! Rust host for SpaceVibe Deck: the unchanged Preact renderer under Tauri 2.
//!
//! The renderer's only door is `window.__deckHost` (`bridge.js`), with the
//! contract of `electron/preload.ts`. It reaches this crate through one
//! command, `deck_invoke(channel, payload)`, dispatched in `dispatch.rs`.

pub mod channels;
pub mod dispatch;
pub mod env;
pub mod order;
pub mod process;
pub mod pty;
pub mod settings;
pub mod store;
pub mod themes;

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::ipc::{Invoke, InvokeBody, InvokeResolver};
use tauri::webview::{NewWindowResponse, WebviewWindowBuilder};
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WindowEvent, Wry};

use dispatch::{AppEmitter, Deck, Reply};
use order::Sequencer;
use pty::PtyManager;

/// Electron's `MAIN_LABEL`; the renderer's session journal keys on it.
const MAIN_LABEL: &str = "main";

const BRIDGE_SOURCE: &str = include_str!("bridge.js");

/// `bridge.js` with the closed sets of `channels.rs` substituted in.
pub fn bridge_script() -> String {
    let list = |names: &[&str]| Value::from(names.to_vec()).to_string();
    BRIDGE_SOURCE
        .replace("__DECK_INVOKABLE__", &list(channels::INVOKABLE))
        .replace("__DECK_EVENTS__", &list(channels::EVENTS))
}

/// Pages this window may show: the bundled app and nothing else. On Windows
/// Tauri serves it from `http://tauri.localhost` (`useHttpsScheme` is off);
/// elsewhere from `tauri://localhost`. Exactly one origin per platform, and no
/// explicit port: anything else would be a server, not the bundle.
pub fn is_app_url(url: &tauri::Url) -> bool {
    let (scheme, host) = if cfg!(windows) {
        ("http", "tauri.localhost")
    } else {
        ("tauri", "localhost")
    };
    url.scheme() == scheme && url.host_str() == Some(host) && url.port().is_none()
}

struct Job {
    app: AppHandle,
    label: String,
    channel: String,
    payload: Value,
    /// The sending document and its call number (`bridge.js`).
    order: Option<(String, u64)>,
    resolver: InvokeResolver<Wry>,
}

/// Where `handle_invoke` leaves every `deck_invoke`.
struct Intake(Mutex<Sender<Job>>);

fn thread(name: &str, run: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(run)
        .unwrap_or_else(|error| panic!("failed to start the {name} thread: {error}"));
}

/// Two threads. `deck-order` puts calls back in the order the page made them
/// and answers the PTY channels itself, which never block, so typing does not
/// wait behind a store write. `deck-dispatch` answers the rest one at a time:
/// Electron's `ipcMain` runs handlers in message order on one thread, and the
/// renderer relies on it (`store_set` then `store_save` without awaiting).
fn spawn_workers() -> Intake {
    let (ordered, queued) = mpsc::channel::<Job>();
    thread("deck-dispatch", move || {
        for job in queued {
            // A modal dialog blocks until the user answers, and a folder probe
            // can hang on a dead drive. Electron keeps serving every other
            // channel meanwhile, so these leave the ordered queue.
            if job.channel.starts_with("dialog_") || job.channel == "dirs_exist" {
                std::thread::spawn(move || run_job(job));
            } else {
                run_job(job);
            }
        }
    });
    let (intake, arriving) = mpsc::channel::<Job>();
    thread("deck-order", move || keep_order(arriving, ordered));
    Intake(Mutex::new(intake))
}

fn keep_order(arriving: Receiver<Job>, ordered: Sender<Job>) {
    let mut windows: HashMap<String, Sequencer<Job>> = HashMap::new();
    let forward = |job: Job| {
        if pty::is_pty_channel(&job.channel) {
            run_pty_job(job);
        } else if let Err(mpsc::SendError(job)) = ordered.send(job) {
            job.resolver.reject("Deck: the host is shutting down");
        }
    };
    loop {
        let deadline = windows.values().filter_map(Sequencer::deadline).min();
        let pause = deadline.map_or(Duration::from_secs(3600), |at| {
            at.saturating_duration_since(Instant::now())
        });
        match arriving.recv_timeout(pause) {
            Ok(mut job) => match job.order.take() {
                None => forward(job),
                Some((epoch, seq)) => {
                    let (app, label) = (job.app.clone(), job.label.clone());
                    let accepted = windows.entry(label.clone()).or_default().accept(
                        &epoch,
                        seq,
                        job,
                        Instant::now(),
                    );
                    if accepted.new_document {
                        // A reloaded page knows none of the old one's panes.
                        app.state::<Arc<PtyManager>>().close_window(&label);
                    }
                    accepted.ready.into_iter().for_each(forward);
                }
            },
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        for sequencer in windows.values_mut() {
            sequencer
                .expire(Instant::now())
                .into_iter()
                .for_each(forward);
        }
    }
}

/// Run one call so that a panic rejects that call by name instead of killing
/// the dispatch thread, which would leave every later call unanswered.
/// State a panic could leave half-changed sits behind mutexes that the host
/// reads through poisoning (`unwrap_or_else(into_inner)`), so the next call
/// still gets an answer.
pub fn guarded(channel: &str, run: impl FnOnce() -> dispatch::Reply) -> dispatch::Reply {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|panic| {
        let reason = panic
            .downcast_ref::<&str>()
            .map(|text| text.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic with no message".into());
        Err(format!(
            "Deck: channel \"{channel}\" failed in the host: {reason}"
        ))
    })
}

fn answer(resolver: InvokeResolver<Wry>, reply: Reply) {
    match reply {
        // `{}` is `undefined` to the bridge, `{ v }` any value including null.
        Ok(Some(value)) => resolver.resolve(json!({ "v": value })),
        Ok(None) => resolver.resolve(json!({})),
        Err(message) => {
            if message.ends_with("is not ported yet") || message.starts_with("Deck: refused") {
                eprintln!("{message}");
            }
            resolver.reject(message);
        }
    }
}

fn run_job(job: Job) {
    let Job {
        app,
        label,
        channel,
        payload,
        resolver,
        ..
    } = job;
    let reply = guarded(&channel, || {
        if channel == "dirs_exist" {
            pty::dirs_exist(&payload)
        } else {
            dispatch::dispatch(&app, &label, &channel, payload)
        }
    });
    answer(resolver, reply);
}

/// A PTY channel answers now or from the thread that has the answer: a new
/// pane's, the reaper, or the process table's.
fn run_pty_job(job: Job) {
    let Job {
        app,
        label,
        channel,
        payload,
        resolver,
        ..
    } = job;
    let resolver = Arc::new(Mutex::new(Some(resolver)));
    let respond = {
        let resolver = resolver.clone();
        move |reply| {
            if let Some(resolver) = resolver.lock().unwrap_or_else(|p| p.into_inner()).take() {
                answer(resolver, reply);
            }
        }
    };
    let failed = guarded(&channel, || {
        pty::route(
            app.state::<Arc<PtyManager>>().inner(),
            Arc::new(AppEmitter(app.clone())),
            &label,
            &channel,
            &payload,
            Box::new(respond.clone()),
        );
        Ok(None)
    });
    if let Err(message) = failed {
        respond(Err(message));
    }
}

/// The page's three commands. Everything else is refused by the capability
/// before it gets here, and by `return false` if it did.
fn handle_invoke(invoke: Invoke<Wry>) -> bool {
    let webview = invoke.message.webview();
    let label = webview.window().label().to_string();
    let body = match invoke.message.payload() {
        InvokeBody::Json(value) => value.clone(),
        InvokeBody::Raw(_) => Value::Null,
    };
    match invoke.message.command() {
        "deck_invoke" => {
            let channel = match body.get("channel") {
                Some(Value::String(name)) => name.clone(),
                other => {
                    let shown = other.map_or("undefined".into(), Value::to_string);
                    invoke.resolver.reject(dispatch::unknown_channel(&shown));
                    return true;
                }
            };
            let payload = body.get("payload").cloned().unwrap_or_else(|| json!({}));
            let order = body
                .get("epoch")
                .and_then(Value::as_str)
                .zip(body.get("seq").and_then(Value::as_u64))
                .map(|(epoch, seq)| (epoch.to_string(), seq));
            let app = webview.app_handle().clone();
            let intake = app.state::<Intake>();
            let sender = intake.0.lock().unwrap_or_else(|p| p.into_inner()).clone();
            let job = Job {
                app: app.clone(),
                label,
                channel,
                payload,
                order,
                resolver: invoke.resolver,
            };
            if let Err(mpsc::SendError(job)) = sender.send(job) {
                job.resolver.reject("Deck: the host is shutting down");
            }
            true
        }
        // `bridge.js` took a pane's output, or just learned of the pane. Not a
        // channel of the table, and outside the call order: it carries no
        // state a later call depends on.
        "deck_pty_ack" => {
            let number = |key: &str| body.get(key).and_then(Value::as_u64);
            if let Some(id) = number("id") {
                let bytes = number("bytes").unwrap_or(0) as usize;
                webview
                    .app_handle()
                    .state::<Arc<PtyManager>>()
                    .acknowledge(&label, id, bytes);
            }
            invoke.resolver.resolve(());
            true
        }
        "deck_caption" => {
            let Some(window) = webview.app_handle().get_webview_window(&label) else {
                invoke.resolver.resolve(());
                return true;
            };
            let result = match body.get("action").and_then(Value::as_str) {
                Some("minimize") => window.minimize(),
                Some("toggle_maximize") => match window.is_maximized() {
                    Ok(true) => window.unmaximize(),
                    Ok(false) => window.maximize(),
                    Err(error) => Err(error),
                },
                // The same path as Electron's caption close: the window's own
                // close request.
                Some("close") => window.close(),
                _ => Ok(()),
            };
            match result {
                Ok(()) => invoke.resolver.resolve(()),
                Err(error) => invoke.resolver.reject(error.to_string()),
            }
            true
        }
        _ => false,
    }
}

fn create_main_window(app: &AppHandle, deck: &Deck) -> tauri::Result<()> {
    let builder = WebviewWindowBuilder::new(app, MAIN_LABEL, WebviewUrl::App("index.html".into()))
        .title("SpaceVibe Deck")
        .inner_size(1100.0, 720.0)
        // No native frame: Deck's 34px frame row is the title bar, as under
        // Electron's `titleBarStyle: "hidden"`. Caption buttons come from
        // `bridge.js`; dragging comes from the page's `app-region: drag`,
        // which WebView2 honours as non-client area.
        .decorations(false)
        // `--bg`'s default, as `backgroundColor` in `electron/main.ts`, so
        // window open and resize do not flash another colour.
        .background_color(tauri::window::Color(0x0a, 0x0a, 0x0a, 0xff))
        .initialization_script(bridge_script())
        .data_directory(env::webview_data_dir(&deck.data_dir))
        // F5 / Ctrl+R would reload the page and discard every pane; Electron
        // has no such keys unless a menu role adds them.
        .browser_accelerator_keys(false)
        // HTML5 drag and drop inside the page (tabs, panes) needs the
        // webview's own handling; a native handler would swallow it.
        .disable_drag_drop_handler()
        // Deck is one local document and must never navigate: the bridge
        // would be injected into whatever loaded next.
        .on_navigation(|url| {
            let allowed = is_app_url(url);
            if !allowed {
                eprintln!("Deck: refused navigation to {url}");
            }
            allowed
        })
        .on_new_window(|url, _features| {
            eprintln!("Deck: refused a new window for {url}");
            NewWindowResponse::Deny
        });
    let builder = match env::webview_browser_args() {
        Some(args) => builder.additional_browser_args(&args),
        None => builder,
    };
    let window = builder.build()?;

    let observed = window.clone();
    window.on_window_event(move |event| match event {
        WindowEvent::Resized(_) => {
            if let Ok(maximized) = observed.is_maximized() {
                let _ = observed.eval(format!(
                    "window.__deckHostCaption&&window.__deckHostCaption.maximized({maximized})"
                ));
            }
        }
        WindowEvent::Destroyed => {
            observed
                .state::<Arc<PtyManager>>()
                .close_window(observed.label());
        }
        _ => {}
    });
    Ok(())
}

pub fn run() {
    let data_dir = match env::data_dir() {
        Ok(dir) => dir,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
    };
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(handle_invoke)
        .setup(move |app| {
            std::fs::create_dir_all(&data_dir)?;
            // State first: the window's page can invoke the moment it exists,
            // and a call that found no `Deck` would panic in `dispatch`.
            app.manage(Deck::new(data_dir, cfg!(debug_assertions)));
            app.manage(PtyManager::new(app.package_info().version.to_string()));
            app.manage(spawn_workers());
            let deck = app.state::<Deck>();
            create_main_window(app.handle(), &deck)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building the Deck Tauri host");
    app.run(|app, event| {
        if let RunEvent::Exit = event {
            if let Some(ptys) = app.try_state::<Arc<PtyManager>>() {
                ptys.kill_all();
            }
            // A debounced write must not be lost on quit.
            if let Some(deck) = app.try_state::<Deck>() {
                deck.stores.save_all();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bridge_carries_the_closed_sets() {
        let script = bridge_script();
        assert!(!script.contains("__DECK_INVOKABLE__"));
        assert!(!script.contains("__DECK_EVENTS__"));
        assert!(script.contains("\"store_load\""));
        assert!(script.contains("\"settings:merged\""));
        assert!(script.contains("Deck: refused an unknown host channel"));
    }

    #[test]
    fn only_the_bundled_app_is_navigable() {
        #[cfg(windows)]
        let (allowed, other_platform) = (
            [
                "http://tauri.localhost/",
                "http://tauri.localhost/index.html",
            ],
            "tauri://localhost/index.html",
        );
        #[cfg(not(windows))]
        let (allowed, other_platform) = (
            ["tauri://localhost/", "tauri://localhost/index.html"],
            "http://tauri.localhost/",
        );
        for url in allowed {
            assert!(is_app_url(&url.parse().unwrap()), "{url}");
        }
        for refused in [
            other_platform,
            "https://tauri.localhost/",
            "http://tauri.localhost:8080/",
            "tauri://localhost:8080/",
            "https://example.com/",
            "http://tauri.localhost.evil.com/",
            "file:///C:/Windows/System32/",
            "about:blank",
            "javascript:alert(1)",
        ] {
            assert!(!is_app_url(&refused.parse().unwrap()), "{refused}");
        }
    }

    #[test]
    fn a_panicking_channel_rejects_by_name_and_the_thread_survives() {
        let reply = guarded("store_get", || panic!("boom"));
        assert_eq!(
            reply,
            Err("Deck: channel \"store_get\" failed in the host: boom".to_string())
        );
        let formatted = guarded("store_set", || panic!("bad {}", 7));
        assert_eq!(
            formatted,
            Err("Deck: channel \"store_set\" failed in the host: bad 7".to_string())
        );
        // The same thread goes on answering.
        assert_eq!(
            guarded("window_label", || Ok(Some(json!("main")))),
            Ok(Some(json!("main")))
        );
    }
}
