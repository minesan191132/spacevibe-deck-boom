//! Settings writes that survive two windows editing at once: the port of
//! `electron/settings-merge.ts`.
//!
//! A window sends the CHANGE, not the result; this host holds the only writer
//! and every window learns the merged value from the `settings:merged`
//! broadcast (sent by `dispatch`).

use serde_json::{Map, Value};

use crate::store::StoreRegistry;

/// Same file and key as `src/settings/settings-store.ts`.
const STORE_FILE: &str = "settings.json";
const STORE_KEY: &str = "settings";
const MALFORMED: &str = "Stored settings are malformed; write blocked";

/// Keys a past version wrote that no version reads any more. Named retirees
/// only: dropping every unknown key would destroy what a NEWER Deck wrote
/// when a user downgrades. Same list as `RETIRED_KEYS` in `settings-merge.ts`.
const RETIRED_KEYS: &[&str] = &[
    "browserWidth",
    "explorerOpen",
    "explorerWidth",
    "colorOverrides",
];

/// Shallow merge: a patch's top-level keys replace their values outright, as
/// `{ ...current, ...patch }`. A patch that is not an object changes nothing.
/// Retired keys are dropped so the next write cleans them off disk.
pub fn merge_settings(current: Option<&Value>, patch: &Value) -> Result<Value, String> {
    let base = match current {
        None => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err(MALFORMED.into()),
    };
    let Value::Object(changes) = patch else {
        // Electron returns `current` itself here; with no current value it
        // writes `undefined`, which JSON drops. An empty object reads the same
        // (every setting at its default) and keeps the stored value an object.
        return Ok(Value::Object(base));
    };
    let mut merged = base;
    // A migration request carries only the marker; decide against the
    // host-owned value so a late window cannot undo a newer opt-out.
    let marker = "agentNotificationsDefaultOn";
    if merged.get(marker) != Some(&Value::Bool(true))
        && changes.get(marker) == Some(&Value::Bool(true))
    {
        merged.insert("agentNotifications".into(), Value::Bool(true));
    }
    for (key, value) in changes {
        merged.insert(key.clone(), value.clone());
    }
    for key in RETIRED_KEYS {
        merged.shift_remove(*key);
    }
    Ok(Value::Object(merged))
}

/// Merge `patch` into the stored settings, save at once and return the result.
/// The save is explicit, not debounced, so a failed write rejects. The
/// `settings:merged` broadcast is the caller's job.
pub fn apply_settings_patch(stores: &StoreRegistry, patch: &Value) -> Result<Value, String> {
    let handle = stores.open(STORE_FILE, 0);
    let current = {
        let mut store = handle.lock();
        if !store.require_object_value(STORE_KEY) {
            return Err(MALFORMED.into());
        }
        store.get(STORE_KEY).cloned()
    };
    let merged = merge_settings(current.as_ref(), patch)?;
    handle.set_unscheduled(STORE_KEY, merged.clone())?;
    handle.save()?;
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn merge(current: Value, patch: Value) -> Value {
        merge_settings(Some(&current), &patch).unwrap()
    }

    #[test]
    fn migrates_notifications_once_and_ignores_a_late_migration_after_opt_out() {
        let migrated = merge(
            json!({ "agentNotifications": false, "fontSize": 16 }),
            json!({ "agentNotificationsDefaultOn": true }),
        );
        assert_eq!(
            migrated,
            json!({ "agentNotifications": true, "agentNotificationsDefaultOn": true, "fontSize": 16 })
        );
        let disabled = merge(migrated, json!({ "agentNotifications": false }));
        assert_eq!(
            merge(disabled, json!({ "agentNotificationsDefaultOn": true })),
            json!({ "agentNotifications": false, "agentNotificationsDefaultOn": true, "fontSize": 16 })
        );
    }

    #[test]
    fn replaces_a_patched_key_and_keeps_the_rest_in_place() {
        let merged = merge(
            json!({ "fontSize": 13, "theme": "dark" }),
            json!({ "fontSize": 15 }),
        );
        assert_eq!(merged, json!({ "fontSize": 15, "theme": "dark" }));
        // Same key order as `{ ...current, ...patch }`.
        assert_eq!(
            serde_json::to_string(&merged).unwrap(),
            "{\"fontSize\":15,\"theme\":\"dark\"}"
        );
    }

    #[test]
    fn replaces_a_nested_value_outright() {
        assert_eq!(
            merge(
                json!({ "colors": { "fg": "#fff", "bg": "#000" } }),
                json!({ "colors": { "fg": "#eee" } })
            ),
            json!({ "colors": { "fg": "#eee" } })
        );
    }

    #[test]
    fn ignores_a_patch_that_is_not_an_object() {
        for patch in [json!("nonsense"), Value::Null, json!([1, 2])] {
            assert_eq!(
                merge(json!({ "fontSize": 13 }), patch),
                json!({ "fontSize": 13 })
            );
        }
    }

    #[test]
    fn treats_absent_settings_as_empty() {
        assert_eq!(
            merge_settings(None, &json!({ "fontSize": 15 })).unwrap(),
            json!({ "fontSize": 15 })
        );
    }

    #[test]
    fn rejects_a_malformed_stored_value() {
        for current in [Value::Null, json!("broken"), json!([1])] {
            assert_eq!(
                merge_settings(Some(&current), &json!({ "fontSize": 15 })).unwrap_err(),
                "Stored settings are malformed; write blocked"
            );
        }
        assert!(merge_settings(Some(&Value::Null), &Value::Null).is_err());
    }

    #[test]
    fn drops_retired_keys_from_the_store_and_from_the_patch() {
        assert_eq!(
            merge(
                json!({ "fontSize": 13, "browserWidth": 420 }),
                json!({ "fontSize": 15 })
            ),
            json!({ "fontSize": 15 })
        );
        assert_eq!(
            merge(json!({ "fontSize": 13 }), json!({ "browserWidth": 500 })),
            json!({ "fontSize": 13 })
        );
        assert_eq!(
            merge(
                json!({ "fontSize": 13, "explorerOpen": true, "explorerWidth": 260 }),
                json!({ "fontSize": 15 })
            ),
            json!({ "fontSize": 15 })
        );
        assert_eq!(
            merge(
                json!({ "themeId": "tokyo-night", "colorOverrides": { "background": "#101014" } }),
                json!({ "fontSize": 15 })
            ),
            json!({ "themeId": "tokyo-night", "fontSize": 15 })
        );
    }

    #[test]
    fn keeps_unknown_keys_that_are_not_retired() {
        assert_eq!(
            merge(json!({ "somethingNewer": true }), json!({ "fontSize": 15 })),
            json!({ "somethingNewer": true, "fontSize": 15 })
        );
    }

    #[test]
    fn applies_a_patch_to_disk_and_returns_the_merge() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            "{\"settings\": {\"fontSize\": 13, \"browserWidth\": 1}, \"other\": 1}",
        )
        .unwrap();
        let stores = StoreRegistry::new(dir.path().to_path_buf());
        let merged = apply_settings_patch(&stores, &json!({ "fontSize": 15 })).unwrap();
        assert_eq!(merged, json!({ "fontSize": 15 }));
        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            written,
            json!({ "settings": { "fontSize": 15 }, "other": 1 })
        );
    }

    #[test]
    fn an_unreadable_settings_file_survives_a_patch_byte_for_byte() {
        for bytes in ["{ \"settings\": ", "{\"settings\": null}", "[]"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("settings.json");
            std::fs::write(&path, bytes).unwrap();
            let stores = StoreRegistry::new(dir.path().to_path_buf());
            assert!(apply_settings_patch(&stores, &json!({ "fontSize": 15 })).is_err());
            stores.save_all();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bytes);
        }
    }
}
