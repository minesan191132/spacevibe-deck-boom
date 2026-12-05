//! The closed channel and event sets of `electron/ipc/channels.ts`, by hand.
//!
//! `scripts/tauri-ipc-parity.test.ts` reads this file as text and fails when
//! `INVOKABLE` or `EVENTS` drift from the Electron table, or when `PORTED`
//! names a channel that is not invokable. Keep each list a flat array of string
//! literals so that test can read it.

/// Every channel the renderer may invoke: `INVOKABLE_CHANNELS` of the Electron
/// table, which is `CHANNELS` plus `PLUGIN_CHANNELS`.
pub const INVOKABLE: &[&str] = &[
    "abort_transfer",
    "account_cancel_sign_in",
    "account_sign_in",
    "account_sign_out",
    "account_state",
    "activate_image_workspace_root",
    "agent_limits_snapshot",
    "agent_registry",
    "agent_signal_config",
    "app_relaunch",
    "app_version",
    "apply_settings_patch",
    "attention_badge_set",
    "begin_update_check",
    "browser_back",
    "browser_close",
    "browser_forward",
    "browser_navigate",
    "browser_open",
    "browser_reload",
    "browser_set_bounds",
    "browser_set_inspect",
    "browser_set_visible",
    "cancel_close_window",
    "cancel_quit",
    "claim_transfer",
    "clipboard_read_text",
    "clipboard_write_text",
    "clone_cancel",
    "clone_start",
    "clone_status",
    "commit_transfer",
    "confirm_close_window",
    "confirm_quit",
    "control_reply",
    "create_directory",
    "create_entry",
    "desktop_environment",
    "detect_agents",
    "dev_servers_release",
    "dev_servers_resolve",
    "dev_servers_set_roots",
    "dev_servers_snapshot",
    "dialog_ask",
    "dialog_message",
    "dialog_open",
    "dirs_exist",
    "end_update_check",
    "external_apps",
    "git_branch",
    "git_changes",
    "git_changes_watch",
    "git_head_file",
    "git_repository",
    "github_star",
    "github_star_state",
    "ignored_paths",
    "kill_pty",
    "list_dir",
    "list_prompt_assets",
    "notification_open_settings",
    "notification_permission_granted",
    "notification_request_permission",
    "notification_send",
    "offer_transfer",
    "open_editor",
    "open_in_app",
    "open_pane_window",
    "pane_attention_report",
    "pick_image_as_data_url",
    "prepare_transfer",
    "pty_cwds",
    "pty_info",
    "pty_kill_foreground",
    "read_file",
    "read_workspace_image_as_data_url",
    "resize_pty",
    "resolve_paths",
    "resume_lookup",
    "scan_workspace_favicon",
    "session_tail",
    "sessions_list",
    "set_dirty_files",
    "shell_open_url",
    "spawn_shell",
    "stage_transfer",
    "stat_files",
    "store_delete",
    "store_get",
    "store_load",
    "store_save",
    "store_set",
    "suspend_menu_accelerators",
    "telemetry_count",
    "telemetry_set_enabled",
    "telemetry_state",
    "themes_import",
    "themes_list",
    "themes_reveal",
    "update_census",
    "update_check",
    "update_download",
    "update_install",
    "update_report_error",
    "usage_snapshot",
    "watch_paths",
    "window_boot_mode",
    "window_close",
    "window_label",
    "window_set_gui_zoom",
    "window_set_title_bar_overlay",
    "window_toggle_maximize",
    "workspace_for_path",
    "worktree_add",
    "write_file",
    "write_pty",
];

/// Events the host emits to a window: `EVENTS` of the Electron table.
pub const EVENTS: &[&str] = &[
    "notification:activated",
    "pty:output",
    "pty:exit",
    "pty:prompt-ready",
    "menu:action",
    "menu:move-pane-to-window",
    "transfer:offer",
    "transfer:settled",
    "quit-requested",
    "window:close-requested",
    "settings:merged",
    "fs:changed",
    "browser:state",
    "browser:grab",
    "browser:navigated",
    "store:write-failed",
    "telemetry:state-changed",
    "hook:event",
    "control:command",
    "git:changed",
    "account:state-changed",
    "clone:changed",
];

/// Channels this host answers. Every other invokable channel rejects with
/// "not ported yet" rather than pretending to succeed.
pub const PORTED: &[&str] = &[
    "app_version",
    "apply_settings_patch",
    "clipboard_read_text",
    "clipboard_write_text",
    "desktop_environment",
    "dialog_ask",
    "dialog_message",
    "dialog_open",
    "dirs_exist",
    "kill_pty",
    "pty_cwds",
    "pty_info",
    "resize_pty",
    "shell_open_url",
    "spawn_shell",
    "store_delete",
    "store_get",
    "store_load",
    "store_save",
    "store_set",
    "themes_list",
    "window_boot_mode",
    "window_close",
    "window_label",
    "window_set_gui_zoom",
    "window_set_title_bar_overlay",
    "window_toggle_maximize",
    "write_pty",
];

pub fn is_invokable(channel: &str) -> bool {
    INVOKABLE.contains(&channel)
}

pub fn is_ported(channel: &str) -> bool {
    PORTED.contains(&channel)
}

pub fn is_event(event: &str) -> bool {
    EVENTS.contains(&event)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_ported_channel_is_invokable() {
        for channel in PORTED {
            assert!(
                is_invokable(channel),
                "{channel} is ported but not invokable"
            );
        }
    }

    #[test]
    fn no_name_is_listed_twice() {
        for list in [INVOKABLE, EVENTS, PORTED] {
            let mut sorted = list.to_vec();
            sorted.sort_unstable();
            sorted.dedup();
            assert_eq!(sorted.len(), list.len());
        }
    }
}
