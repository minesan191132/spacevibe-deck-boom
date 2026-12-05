//! Persistent key/value files: the port of `electron/store.ts` and the
//! `store_*` handlers of `electron/ipc/register-store.ts`.
//!
//! Writes are atomic, and an unreadable store is write-locked: a failed read
//! must never become permission to replace the user's recoverable bytes with
//! defaults.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{json, Map, Value};

/// The store files Deck owns, exactly as `register-store.ts` lists them. An
/// allowlist, because `file` reaches `base.join(file)` and `../` would escape.
pub const STORE_FILES: &[&str] = &[
    "settings.json",
    "workspaces.json",
    "presets.json",
    "logo.json",
    "workspace-logos.json",
    "update-attempt.json",
    // The repository rail's collapse state, and nothing else.
    "repositories.json",
    // Session journal: live window records and the per-workspace archive.
    "session.json",
];
const SETTINGS_STORE: &str = "settings.json";
const SETTINGS_KEY: &str = "settings";
const SESSION_STORE: &str = "session.json";
const SESSION_LABELS_KEY: &str = "windowLabels";
const WINDOW_RECORD_PREFIX: &str = "window:";

/// Called when a background write fails. A debounced write has no caller to
/// reject, and dropping its error is how a full disk used to look like a save.
pub type WriteFailed = Arc<dyn Fn() + Send + Sync>;

pub struct JsonStore {
    path: PathBuf,
    name: String,
    data: Map<String, Value>,
    /// False when the file EXISTS but could not be turned into an object. A
    /// missing file is a fresh install; an unreadable one holds the user's
    /// real configuration and is write-locked.
    readable: bool,
    fresh: bool,
    autosave_ms: u64,
    /// Bumped by every change and every explicit save, so a debounced write
    /// that lost the race does nothing.
    generation: u64,
    dirty: bool,
    on_write_failed: Option<WriteFailed>,
}

impl JsonStore {
    fn open(path: PathBuf, name: &str, autosave_ms: u64) -> Self {
        let mut store = Self {
            path,
            name: name.to_string(),
            data: Map::new(),
            readable: true,
            fresh: true,
            autosave_ms,
            generation: 0,
            dirty: false,
            on_write_failed: None,
        };
        store.load();
        store
    }

    fn load(&mut self) {
        self.data = Map::new();
        match fs::read(&self.path) {
            Ok(bytes) => {
                self.fresh = false;
                match serde_json::from_slice::<Value>(&bytes) {
                    Ok(Value::Object(map)) => {
                        self.data = map;
                        self.readable = true;
                    }
                    // Valid JSON that is not an object is corrupt, not empty.
                    Ok(_) => self.readable = false,
                    Err(error) => {
                        self.readable = false;
                        eprintln!("Deck: could not read {}: {error}", self.path.display());
                    }
                }
            }
            // Not-found is the only benign case: every other reason (a
            // directory, a lock, a permission) means real data sits unread.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.readable = true;
                self.fresh = true;
            }
            Err(error) => {
                self.readable = false;
                self.fresh = false;
                eprintln!("Deck: could not read {}: {error}", self.path.display());
            }
        }
    }

    pub fn load_state(&self) -> Value {
        json!({
            "state": if self.readable { "ready" } else { "unreadable" },
            "fresh": self.fresh,
        })
    }

    pub fn is_readable(&self) -> bool {
        self.readable
    }

    /// Require one key to be an object when present; otherwise lock the store
    /// as if its JSON were malformed. An absent value stays healthy so
    /// defaults can seed it.
    pub fn require_object_value(&mut self, key: &str) -> bool {
        if !self.readable {
            return false;
        }
        let usable = matches!(self.data.get(key), None | Some(Value::Object(_)));
        if !usable {
            self.readable = false;
            self.fresh = false;
        }
        usable
    }

    /// Re-read only a write-locked store, so a repaired file recovers without
    /// risking a healthy store's unsaved changes.
    fn retry_unreadable(&mut self) {
        if !self.readable {
            self.load();
        }
    }

    fn assert_writable(&self) -> Result<(), String> {
        if self.readable {
            Ok(())
        } else {
            Err(format!("{} is unreadable; write blocked", self.name))
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.data.get(key)
    }

    fn write_now(&mut self) -> Result<(), String> {
        self.assert_writable()?;
        let contents = serde_json::to_string_pretty(&self.data).map_err(|e| e.to_string())?;
        write_atomically(&self.path, &contents)
            .map_err(|error| format!("Deck: could not write {}: {error}", self.name))?;
        self.dirty = false;
        Ok(())
    }
}

/// A shared, lockable store. Every write path goes through here so the
/// debounce and the failure report cannot be bypassed.
#[derive(Clone)]
pub struct StoreHandle(Arc<Mutex<JsonStore>>);

impl StoreHandle {
    pub fn lock(&self) -> MutexGuard<'_, JsonStore> {
        // A panic while holding the lock leaves plain data behind; keep serving it.
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn set(&self, key: &str, value: Value) -> Result<(), String> {
        let mut store = self.lock();
        store.assert_writable()?;
        store.data.insert(key.to_string(), value);
        self.schedule_save(store);
        Ok(())
    }

    pub fn delete(&self, key: &str) -> Result<(), String> {
        let mut store = self.lock();
        store.assert_writable()?;
        // `shift_remove` keeps the order of the remaining keys, as the
        // object rest spread in `store.ts` does.
        store.data.shift_remove(key);
        self.schedule_save(store);
        Ok(())
    }

    /// Flush now and report this attempt's outcome to the caller.
    pub fn save(&self) -> Result<(), String> {
        let mut store = self.lock();
        store.assert_writable()?;
        store.generation += 1;
        store.write_now()
    }

    /// Change without scheduling: the caller saves explicitly right after.
    pub fn set_unscheduled(&self, key: &str, value: Value) -> Result<(), String> {
        let mut store = self.lock();
        store.assert_writable()?;
        store.data.insert(key.to_string(), value);
        store.dirty = true;
        Ok(())
    }

    fn schedule_save(&self, mut store: MutexGuard<'_, JsonStore>) {
        store.generation += 1;
        store.dirty = true;
        if store.autosave_ms == 0 {
            let result = store.write_now();
            let report = store.on_write_failed.clone();
            drop(store);
            report_failure(result, report);
            return;
        }
        let generation = store.generation;
        let delay = Duration::from_millis(store.autosave_ms);
        drop(store);
        let handle = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            let mut store = handle.lock();
            if store.generation != generation || !store.dirty {
                return;
            }
            let result = store.write_now();
            let report = store.on_write_failed.clone();
            drop(store);
            report_failure(result, report);
        });
    }
}

fn report_failure(result: Result<(), String>, report: Option<WriteFailed>) {
    if let Err(error) = result {
        eprintln!("{error}");
        if let Some(report) = report {
            report();
        }
    }
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Write a sibling temp file and rename it over the target, as
/// `electron/fs/write.ts` does. The temp is created with `create_new`
/// (O_EXCL), so a planted file or link at that name fails the write instead
/// of receiving it, and a failed write removes its temp.
pub fn write_atomically(path: &Path, contents: &str) -> io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::other("a store path has no parent directory"))?;
    fs::create_dir_all(directory)?;
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed) + 1;
    let temp = directory.join(format!(".{file_name}.{}.{counter}.tmp", std::process::id()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// One store per file name per process, so two windows never hold diverging
/// copies of one file.
pub struct StoreRegistry {
    base: PathBuf,
    stores: Mutex<HashMap<String, StoreHandle>>,
    /// Files a renderer opened with `store_load`. `store_get` and friends
    /// answer nothing for any other file, as `openStores` does in
    /// `register-store.ts`, even when the host opened it for its own use.
    loaded: Mutex<HashSet<String>>,
}

impl StoreRegistry {
    pub fn new(base: PathBuf) -> Self {
        Self {
            base,
            stores: Mutex::new(HashMap::new()),
            loaded: Mutex::new(HashSet::new()),
        }
    }

    /// Open and load a store. The first caller's options win; a later open
    /// of a write-locked store re-reads it.
    pub fn open(&self, file: &str, autosave_ms: u64) -> StoreHandle {
        let mut stores = self.stores.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = stores.get(file) {
            existing.lock().retry_unreadable();
            return existing.clone();
        }
        let handle = StoreHandle(Arc::new(Mutex::new(JsonStore::open(
            self.base.join(file),
            file,
            autosave_ms,
        ))));
        stores.insert(file.to_string(), handle.clone());
        handle
    }

    fn renderer_store(&self, file: &str) -> Option<StoreHandle> {
        if !self
            .loaded
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(file)
        {
            return None;
        }
        self.stores
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(file)
            .cloned()
    }

    /// Flush every store with unsaved changes, once, on quit. A locked store
    /// is skipped: it has nothing it may write.
    pub fn save_all(&self) {
        let stores: Vec<StoreHandle> = self
            .stores
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect();
        for handle in stores {
            let mut store = handle.lock();
            if store.readable && store.dirty {
                store.generation += 1;
                if let Err(error) = store.write_now() {
                    eprintln!("Deck: a store failed to flush on quit: {error}");
                }
            }
        }
    }
}

/// `String(value)` for the values a payload can carry, for error messages
/// and for keys, which JavaScript coerces the same way.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
        Some(other) => other.to_string(),
    }
}

fn assert_store_file(payload: &Value) -> Result<&'static str, String> {
    let file = payload.get("file");
    file.and_then(Value::as_str)
        .and_then(|name| STORE_FILES.iter().copied().find(|known| *known == name))
        .ok_or_else(|| format!("Unknown store file: {}", js_string(file)))
}

/// `Number(autoSave) || 0`; anything not above zero writes at once.
fn autosave_ms(value: Option<&Value>) -> u64 {
    let number = match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::Bool(true)) => 1.0,
        Some(Value::String(text)) => text.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    };
    if number.is_finite() && number > 0.0 {
        number.ceil() as u64
    } else {
        0
    }
}

pub fn store_load(
    registry: &StoreRegistry,
    payload: &Value,
    on_write_failed: WriteFailed,
) -> Result<Value, String> {
    let file = assert_store_file(payload)?;
    let handle = registry.open(file, autosave_ms(payload.get("autoSave")));
    let mut store = handle.lock();
    store.on_write_failed = Some(on_write_failed);
    if file == SETTINGS_STORE {
        store.require_object_value(SETTINGS_KEY);
    }
    // Defaults seed keys the file does not have yet. An unreadable file is
    // never seeded: defaults are not evidence its bytes may be replaced.
    let mut seeded = false;
    if store.readable {
        if let Some(Value::Object(defaults)) = payload.get("defaults") {
            for (key, value) in defaults {
                if !store.data.contains_key(key) {
                    store.data.insert(key.clone(), value.clone());
                    seeded = true;
                }
            }
        }
    }
    let state = store.load_state();
    if seeded {
        handle.schedule_save(store);
    } else {
        drop(store);
    }
    registry
        .loaded
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(file.to_string());
    Ok(state)
}

pub fn store_get(registry: &StoreRegistry, payload: &Value) -> Result<Option<Value>, String> {
    let file = assert_store_file(payload)?;
    let key = js_string(payload.get("key"));
    let Some(handle) = registry.renderer_store(file) else {
        return Ok(None);
    };
    let store = handle.lock();
    if file == SESSION_STORE && key == SESSION_LABELS_KEY {
        // Derived from the records in this one snapshot: a renderer-kept
        // index lost concurrent windows' records.
        let labels: Vec<Value> = store
            .data
            .keys()
            .filter_map(|entry| entry.strip_prefix(WINDOW_RECORD_PREFIX))
            .filter(|label| !label.is_empty())
            .map(|label| json!(label))
            .collect();
        return Ok(Some(Value::Array(labels)));
    }
    Ok(store.get(&key).cloned())
}

pub fn store_set(registry: &StoreRegistry, payload: &Value) -> Result<(), String> {
    let file = assert_store_file(payload)?;
    let key = js_string(payload.get("key"));
    let Some(handle) = registry.renderer_store(file) else {
        return Ok(());
    };
    match payload.get("value") {
        Some(value) => handle.set(&key, value.clone()),
        // `undefined` crosses as an absent key, and JSON drops an undefined
        // value on write: the key is gone either way.
        None => handle.delete(&key),
    }
}

pub fn store_delete(registry: &StoreRegistry, payload: &Value) -> Result<(), String> {
    let file = assert_store_file(payload)?;
    let key = js_string(payload.get("key"));
    match registry.renderer_store(file) {
        Some(handle) => handle.delete(&key),
        None => Ok(()),
    }
}

pub fn store_save(registry: &StoreRegistry, payload: &Value) -> Result<(), String> {
    let file = assert_store_file(payload)?;
    match registry.renderer_store(file) {
        Some(handle) => handle.save(),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn quiet() -> WriteFailed {
        Arc::new(|| {})
    }

    fn load(registry: &StoreRegistry, file: &str, defaults: Value) -> Result<Value, String> {
        store_load(
            registry,
            &json!({ "file": file, "defaults": defaults, "autoSave": 0 }),
            quiet(),
        )
    }

    fn get(registry: &StoreRegistry, file: &str, key: &str) -> Option<Value> {
        store_get(registry, &json!({ "file": file, "key": key })).unwrap()
    }

    #[test]
    fn refuses_a_file_outside_the_allowlist() {
        let dir = tempfile::tempdir().unwrap();
        let registry = StoreRegistry::new(dir.path().to_path_buf());
        for (file, shown) in [
            (json!("../settings.json"), "../settings.json"),
            (json!("other.json"), "other.json"),
            (json!(5), "5"),
            (Value::Null, "null"),
        ] {
            let payload = json!({ "file": file, "key": "k", "value": 1 });
            let expected = format!("Unknown store file: {shown}");
            assert_eq!(
                store_load(&registry, &payload, quiet()).unwrap_err(),
                expected
            );
            assert_eq!(store_get(&registry, &payload).unwrap_err(), expected);
            assert_eq!(store_set(&registry, &payload).unwrap_err(), expected);
            assert_eq!(store_delete(&registry, &payload).unwrap_err(), expected);
            assert_eq!(store_save(&registry, &payload).unwrap_err(), expected);
        }
        let mut written: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert!(written.is_empty(), "{:?}", written.pop());
        assert!(!dir.path().parent().unwrap().join("settings.json").exists());
    }

    #[test]
    fn every_allowlisted_file_loads() {
        let dir = tempfile::tempdir().unwrap();
        let registry = StoreRegistry::new(dir.path().to_path_buf());
        for file in STORE_FILES {
            assert_eq!(
                load(&registry, file, json!({})).unwrap(),
                json!({ "state": "ready", "fresh": true })
            );
        }
    }

    #[test]
    fn load_get_set_save_delete_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let registry = StoreRegistry::new(dir.path().to_path_buf());
        assert_eq!(
            load(&registry, "presets.json", json!({ "presets": [] })).unwrap(),
            json!({ "state": "ready", "fresh": true })
        );
        // Defaults seed a fresh store.
        assert_eq!(get(&registry, "presets.json", "presets"), Some(json!([])));
        assert_eq!(get(&registry, "presets.json", "missing"), None);

        store_set(
            &registry,
            &json!({ "file": "presets.json", "key": "b", "value": { "x": 1 } }),
        )
        .unwrap();
        store_set(
            &registry,
            &json!({ "file": "presets.json", "key": "a", "value": "text" }),
        )
        .unwrap();
        store_save(&registry, &json!({ "file": "presets.json" })).unwrap();
        // Insertion order and two-space indentation, as `JSON.stringify(data, null, 2)`.
        assert_eq!(
            fs::read_to_string(dir.path().join("presets.json")).unwrap(),
            "{\n  \"presets\": [],\n  \"b\": {\n    \"x\": 1\n  },\n  \"a\": \"text\"\n}"
        );

        store_delete(&registry, &json!({ "file": "presets.json", "key": "b" })).unwrap();
        store_save(&registry, &json!({ "file": "presets.json" })).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("presets.json")).unwrap(),
            "{\n  \"presets\": [],\n  \"a\": \"text\"\n}"
        );
        assert_eq!(get(&registry, "presets.json", "b"), None);

        // A second process reads what the first wrote, and defaults do not
        // replace a stored value.
        let reopened = StoreRegistry::new(dir.path().to_path_buf());
        assert_eq!(
            load(&reopened, "presets.json", json!({ "a": "default" })).unwrap(),
            json!({ "state": "ready", "fresh": false })
        );
        assert_eq!(get(&reopened, "presets.json", "a"), Some(json!("text")));
    }

    #[test]
    fn a_store_the_renderer_never_loaded_answers_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let registry = StoreRegistry::new(dir.path().to_path_buf());
        assert_eq!(get(&registry, "logo.json", "logo"), None);
        store_set(
            &registry,
            &json!({ "file": "logo.json", "key": "k", "value": 1 }),
        )
        .unwrap();
        store_save(&registry, &json!({ "file": "logo.json" })).unwrap();
        assert!(!dir.path().join("logo.json").exists());
    }

    #[test]
    fn an_unreadable_store_stays_locked() {
        for bytes in ["{ not json", "[1, 2]", "\"text\"", "null"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("workspaces.json");
            fs::write(&path, bytes).unwrap();
            let registry = StoreRegistry::new(dir.path().to_path_buf());
            assert_eq!(
                load(&registry, "workspaces.json", json!({ "workspaces": [] })).unwrap(),
                json!({ "state": "unreadable", "fresh": false }),
                "{bytes}"
            );
            // Defaults were not seeded over it.
            assert_eq!(get(&registry, "workspaces.json", "workspaces"), None);
            let blocked = "workspaces.json is unreadable; write blocked";
            let set = json!({ "file": "workspaces.json", "key": "k", "value": 1 });
            assert_eq!(store_set(&registry, &set).unwrap_err(), blocked);
            let delete = json!({ "file": "workspaces.json", "key": "k" });
            assert_eq!(store_delete(&registry, &delete).unwrap_err(), blocked);
            let save = json!({ "file": "workspaces.json" });
            assert_eq!(store_save(&registry, &save).unwrap_err(), blocked);
            // Loading again does not unlock it while the bytes are still bad.
            assert_eq!(
                load(&registry, "workspaces.json", json!({})).unwrap(),
                json!({ "state": "unreadable", "fresh": false })
            );
            registry.save_all();
            assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn a_directory_in_place_of_the_file_is_unreadable_not_fresh() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("presets.json")).unwrap();
        let registry = StoreRegistry::new(dir.path().to_path_buf());
        assert_eq!(
            load(&registry, "presets.json", json!({})).unwrap(),
            json!({ "state": "unreadable", "fresh": false })
        );
    }

    #[test]
    fn settings_whose_value_is_not_an_object_are_locked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, "{\"settings\": null}").unwrap();
        let registry = StoreRegistry::new(dir.path().to_path_buf());
        assert_eq!(
            load(&registry, "settings.json", json!({})).unwrap(),
            json!({ "state": "unreadable", "fresh": false })
        );
        let set = json!({ "file": "settings.json", "key": "settings", "value": {} });
        assert_eq!(
            store_set(&registry, &set).unwrap_err(),
            "settings.json is unreadable; write blocked"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"settings\": null}");
    }

    #[test]
    fn a_repaired_store_unlocks_on_the_next_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("presets.json");
        fs::write(&path, "{ broken").unwrap();
        let registry = StoreRegistry::new(dir.path().to_path_buf());
        load(&registry, "presets.json", json!({})).unwrap();
        fs::write(&path, "{\"presets\": [1]}").unwrap();
        assert_eq!(
            load(&registry, "presets.json", json!({})).unwrap(),
            json!({ "state": "ready", "fresh": false })
        );
        assert_eq!(get(&registry, "presets.json", "presets"), Some(json!([1])));
    }

    #[test]
    fn session_window_labels_come_from_the_records() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("session.json"),
            "{\"windowLabels\": [\"missing\"], \"window:main\": {}, \"window:deck-1\": {}, \"window:\": {}, \"archive\": {}}",
        )
        .unwrap();
        let registry = StoreRegistry::new(dir.path().to_path_buf());
        load(&registry, "session.json", json!({})).unwrap();
        assert_eq!(
            get(&registry, "session.json", "windowLabels"),
            Some(json!(["main", "deck-1"]))
        );
    }

    #[test]
    fn a_failed_background_write_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let registry = StoreRegistry::new(dir.path().to_path_buf());
        let failures = Arc::new(AtomicUsize::new(0));
        let counter = failures.clone();
        store_load(
            &registry,
            &json!({ "file": "logo.json", "defaults": {}, "autoSave": 0 }),
            Arc::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .unwrap();
        // A directory where the file belongs makes the rename fail.
        fs::create_dir(dir.path().join("logo.json")).unwrap();
        store_set(
            &registry,
            &json!({ "file": "logo.json", "key": "k", "value": 1 }),
        )
        .unwrap();
        assert_eq!(failures.load(Ordering::SeqCst), 1);
        assert!(store_save(&registry, &json!({ "file": "logo.json" })).is_err());
        // The failed write left no temp file behind.
        let names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["logo.json".to_string()]);
    }

    #[test]
    fn a_debounced_write_lands_after_the_delay() {
        let dir = tempfile::tempdir().unwrap();
        let registry = StoreRegistry::new(dir.path().to_path_buf());
        store_load(
            &registry,
            &json!({ "file": "repositories.json", "defaults": {}, "autoSave": 50 }),
            quiet(),
        )
        .unwrap();
        store_set(
            &registry,
            &json!({ "file": "repositories.json", "key": "k", "value": 1 }),
        )
        .unwrap();
        let path = dir.path().join("repositories.json");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !path.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\n  \"k\": 1\n}");
    }
}
