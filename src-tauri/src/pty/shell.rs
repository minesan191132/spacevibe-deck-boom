//! Which shell a pane runs, where, and with what environment:
//! `electron/pty/spawn.ts` and the shell launch of
//! `electron/platform/windows.ts`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use portable_pty::CommandBuilder;

/// The prompt Deck injects, `PROMPT_INTEGRATION` of `windows.ts`: OSC 133 for
/// prompt-ready and OSC 9;9 for the working directory, wrapped around the
/// user's own prompt. A test holds it to the Electron source.
pub const PROMPT_INTEGRATION: &str = r##"$Global:__DeckOriginalPrompt = $function:Prompt;
function Global:prompt {
  $loc = $executionContext.SessionState.Path.CurrentLocation;
  $out = "$([char]27)]133;A$([char]7)";
  if ($loc.Provider.Name -eq "FileSystem") {
    $out += "$([char]27)]9;9;`"$($loc.ProviderPath)`"$([char]7)";
  }
  if ($null -ne $Global:__DeckOriginalPrompt) {
    $out += $Global:__DeckOriginalPrompt.Invoke();
  } else {
    $out += "PS $loc$('>' * ($nestedPromptLevel + 1)) ";
  }
  $out += "$([char]27)]133;B$([char]7)";
  return $out;
}"##;

/// Variables that name the agent or pane Deck itself may have been started
/// from. A pane that inherited them would look like a nested agent, or post
/// to another Deck's hooks.
const INHERITED: &[&str] = &[
    "DECK_AGENT_ID",
    "DECK_AGENT_NESTED",
    "DECK_AGENT_PID",
    "CLAUDECODE",
    "CLAUDE_PID",
    "DECK_CLAUDE_HOOK_SCRIPT",
    "DECK_CODEX_HOOK_SCRIPT",
    "DECK_HOOK_PORT",
];

/// PowerShell 7 if installed, else Windows PowerShell: each from `PATH`, then
/// its usual folder. Never `cmd.exe`, which would silently lose the prompt
/// integration.
pub fn find_powershell(
    var: impl Fn(&str) -> Option<OsString>,
    is_file: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let search_path = var("PATH").unwrap_or_default();
    [
        ("pwsh.exe", "ProgramFiles", r"PowerShell\7"),
        (
            "powershell.exe",
            "SystemRoot",
            r"System32\WindowsPowerShell\v1.0",
        ),
    ]
    .into_iter()
    .find_map(|(name, root, folder)| {
        let installed = var(root).map(|root| PathBuf::from(root).join(folder));
        std::env::split_paths(&search_path)
            .chain(installed)
            .map(|directory| directory.join(name))
            .find(|path| path.is_absolute() && is_file(path))
    })
}

/// `None` is the only request for Home. A named folder must be that live
/// folder: failing closed keeps a tab from claiming one folder while its shell
/// runs in another.
pub fn resolve_cwd(cwd: Option<&str>, home: &str) -> Result<String, String> {
    let Some(cwd) = cwd else {
        return Ok(home.to_string());
    };
    if cwd.is_empty() {
        return Err("The requested working directory is empty.".into());
    }
    match std::fs::metadata(cwd) {
        Ok(found) if found.is_dir() => Ok(cwd.to_string()),
        Ok(_) => Err(format!(
            "The requested working directory is not a directory: {cwd}"
        )),
        Err(_) => Err(format!(
            "The requested working directory is unavailable: {cwd}"
        )),
    }
}

/// Environment names compare without case on Windows.
fn same_name(left: &OsString, right: &str) -> bool {
    if cfg!(windows) {
        left.to_string_lossy().eq_ignore_ascii_case(right)
    } else {
        left == right
    }
}

fn value_of<'a>(env: &'a [(OsString, OsString)], name: &str) -> Option<&'a OsString> {
    env.iter()
        .find(|(key, _)| same_name(key, name))
        .map(|(_, value)| value)
}

fn set(env: &mut Vec<(OsString, OsString)>, name: &str, value: impl Into<OsString>) {
    match env.iter_mut().find(|(key, _)| same_name(key, name)) {
        Some(entry) => entry.1 = value.into(),
        None => env.push((name.into(), value.into())),
    }
}

/// `PATH` with `directory` joined at the end, every folder once
/// (`mergeWindowsPath`).
fn merge_path(current: &str, directory: &str) -> String {
    let mut seen = Vec::new();
    let mut merged = Vec::new();
    for entry in current.split(';').chain([directory]) {
        if entry.trim().is_empty() {
            continue;
        }
        let key = entry.trim_end_matches('\\').to_lowercase();
        if !seen.contains(&key) {
            seen.push(key);
            merged.push(entry);
        }
    }
    merged.join(";")
}

/// `buildEnv` of `spawn.ts` over the host's own environment, plus
/// `addLocalBinToPath`: Claude Code's native installer puts `claude.exe` in
/// `%USERPROFILE%\.local\bin` and does not add it to `PATH`. The hook port,
/// scripts and wrappers arrive with A2.
pub fn pane_env(
    base: Vec<(OsString, OsString)>,
    version: &str,
    pane_id: u64,
    hook_token: &str,
    is_directory: impl Fn(&Path) -> bool,
) -> Vec<(OsString, OsString)> {
    let mut env = base;
    env.retain(|(key, _)| !INHERITED.iter().any(|name| same_name(key, name)));
    set(&mut env, "TERM", "xterm-256color");
    set(&mut env, "COLORTERM", "truecolor");
    set(&mut env, "TERM_PROGRAM", "SpaceVibeDeck");
    set(&mut env, "TERM_PROGRAM_VERSION", version);
    if cfg!(target_os = "macos") {
        set(&mut env, "ConEmuANSI", "ON");
    }
    set(&mut env, "DECK_PANE_ID", pane_id.to_string());
    set(&mut env, "DECK_HOOK_TOKEN", hook_token);
    if cfg!(windows) {
        if let Some(profile) = value_of(&env, "USERPROFILE").filter(|v| !v.is_empty()) {
            let local_bin = Path::new(profile).join(".local").join("bin");
            if is_directory(&local_bin) {
                let current = value_of(&env, "PATH")
                    .map(|v| v.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let merged = merge_path(&current, &local_bin.to_string_lossy());
                set(&mut env, "PATH", merged);
            }
        }
    }
    env
}

fn user_home() -> Result<String, String> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var(key)
        .ok()
        .filter(|home| !home.is_empty())
        .ok_or_else(|| "The user's home directory is unavailable".into())
}

/// The secret a pane's hooks will prove themselves with (A2).
fn hook_token() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The command for pane `pane_id`, started in `cwd`.
pub fn command(version: &str, pane_id: u64, cwd: Option<&str>) -> Result<CommandBuilder, String> {
    #[cfg(windows)]
    let mut command = {
        let shell = find_powershell(|name| std::env::var_os(name), |path| path.is_file())
            .ok_or("No supported PowerShell executable was found. Install PowerShell 7 or enable Windows PowerShell.")?;
        let mut command = CommandBuilder::new(shell);
        command.args(["-NoLogo", "-NoExit", "-Command", PROMPT_INTEGRATION]);
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
        let mut command = CommandBuilder::new(shell);
        command.arg("-l");
        command
    };
    command.cwd(resolve_cwd(cwd, &user_home()?)?);
    // `CommandBuilder` starts from the registry's environment, which is not
    // what this process runs with; Electron hands on `process.env`.
    command.env_clear();
    let base = std::env::vars_os().collect();
    for (key, value) in pane_env(base, version, pane_id, &hook_token()?, |p| p.is_dir()) {
        command.env(key, value);
    }
    Ok(command)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    /// The prompt is the whole cwd story on Windows, so it is held to the
    /// Electron source character for character.
    #[test]
    fn the_injected_prompt_is_the_electron_one() {
        let source = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../electron/platform/windows.ts"),
        )
        .unwrap()
        .replace("\r\n", "\n");
        let start = "export const PROMPT_INTEGRATION = `";
        let from = source.find(start).unwrap() + start.len();
        let to = from + source[from..].find("}`;").unwrap() + 1;
        // The only escape the template literal uses is `\``.
        assert_eq!(PROMPT_INTEGRATION, source[from..to].replace("\\`", "`"));
    }

    #[cfg(windows)]
    fn find(installed: &[&str]) -> Option<PathBuf> {
        let var = |name: &str| {
            let value = match name {
                "PATH" => r"relative;C:\tools",
                "ProgramFiles" => r"C:\Program Files",
                "SystemRoot" => r"C:\Windows",
                _ => return None,
            };
            Some(OsString::from(value))
        };
        find_powershell(var, |path: &Path| {
            installed.iter().any(|file| path == Path::new(file))
        })
    }

    #[cfg(windows)]
    #[test]
    fn pwsh_wins_and_windows_powershell_is_the_only_fallback() {
        let pwsh = r"C:\Program Files\PowerShell\7\pwsh.exe";
        let inbox = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";
        assert_eq!(find(&[r"C:\tools\powershell.exe", pwsh]), Some(pwsh.into()));
        assert_eq!(
            find(&[r"C:\tools\pwsh.exe", pwsh]),
            Some(r"C:\tools\pwsh.exe".into())
        );
        assert_eq!(find(&[inbox]), Some(inbox.into()));
        assert_eq!(find(&[r"C:\tools\cmd.exe", r"relative\pwsh.exe"]), None);
    }

    #[test]
    fn a_working_directory_is_home_or_exactly_the_live_folder_named() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().to_string_lossy().into_owned();
        assert_eq!(resolve_cwd(None, "the-home"), Ok("the-home".into()));
        assert_eq!(resolve_cwd(Some(&live), "h"), Ok(live.clone()));
        assert_eq!(
            resolve_cwd(Some(""), "h"),
            Err("The requested working directory is empty.".into())
        );
        let gone = format!("{live}\\gone");
        assert_eq!(
            resolve_cwd(Some(&gone), "h"),
            Err(format!(
                "The requested working directory is unavailable: {gone}"
            ))
        );
        let file = dir.path().join("f");
        std::fs::write(&file, "x").unwrap();
        let file = file.to_string_lossy().into_owned();
        assert_eq!(
            resolve_cwd(Some(&file), "h"),
            Err(format!(
                "The requested working directory is not a directory: {file}"
            ))
        );
    }

    fn env(base: &[(&str, &str)], local_bin: bool) -> HashMap<String, String> {
        let base = base.iter().map(|(k, v)| (k.into(), v.into())).collect();
        pane_env(base, "2.13.0", 7, "secret", |_| local_bin)
            .into_iter()
            .map(|(k, v)| (k.into_string().unwrap(), v.into_string().unwrap()))
            .collect()
    }

    #[test]
    fn a_pane_gets_deck_s_environment_and_none_of_an_outer_agent_s_marks() {
        let reply = env(
            &[
                ("KEEP", "yes"),
                ("TERM", "dumb"),
                ("DECK_AGENT_ID", "claude"),
                ("DECK_AGENT_NESTED", "1"),
                ("DECK_AGENT_PID", "5"),
                ("CLAUDECODE", "1"),
                ("CLAUDE_PID", "5"),
                ("DECK_CLAUDE_HOOK_SCRIPT", "outer"),
                ("DECK_CODEX_HOOK_SCRIPT", "outer"),
                ("DECK_HOOK_PORT", "9"),
                ("DECK_PANE_ID", "99"),
            ],
            false,
        );
        let expected = [
            ("KEEP", "yes"),
            ("TERM", "xterm-256color"),
            ("COLORTERM", "truecolor"),
            ("TERM_PROGRAM", "SpaceVibeDeck"),
            ("TERM_PROGRAM_VERSION", "2.13.0"),
            ("DECK_PANE_ID", "7"),
            ("DECK_HOOK_TOKEN", "secret"),
        ];
        let mut expected: HashMap<String, String> = expected
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        if cfg!(target_os = "macos") {
            expected.insert("ConEmuANSI".into(), "ON".into());
        }
        assert_eq!(reply, expected);
    }

    #[cfg(windows)]
    #[test]
    fn the_claude_installer_folder_joins_path_once() {
        let base = [("USERPROFILE", r"C:\u"), ("Path", r"C:\a;C:\A\;;C:\b")];
        assert_eq!(env(&base, true)["Path"], r"C:\a;C:\b;C:\u\.local\bin");
        assert_eq!(env(&base, false)["Path"], r"C:\a;C:\A\;;C:\b");
    }
}
