//! What a pane's processes mean: `electron/platform/classify.ts`, with the
//! Windows `foregroundProcess` of `platform/windows.ts` choosing which process
//! is asked. `scripts/tauri-classification-parity.test.ts` and the tests here
//! read one fixture, so the two cannot drift unnoticed.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::Value;

use super::table::Row;

/// `ACTIVE_AGENT_IDS` of the agent registry, in its order. A built-in id is its
/// binary's name. A withdrawn agent is a busy shell on purpose.
pub const ACTIVE_AGENT_IDS: &[&str] = &[
    "claude", "codex", "opencode", "agy", "gemini", "copilot", "amp", "kimi", "kiro-cli", "grok",
    "vibe", "droid",
];

/// Shell names; only the original interactive pane shell can mean idle.
const SHELL_NAMES: &[&str] = &[
    "zsh",
    "bash",
    "fish",
    "sh",
    "dash",
    "nu",
    "pwsh",
    "powershell",
];

const EXECUTABLE_SUFFIXES: &[&str] = &[".exe", ".cmd", ".bat", ".ps1"];

const INTERPRETER_NAMES: &[&str] = &[
    "node",
    "bun",
    "deno",
    "python",
    "python3",
    "ruby",
    "perl",
    "zsh",
    "bash",
    "fish",
    "sh",
    "dash",
    "pwsh",
    "powershell",
];

const MATCHER_BINARY_MAX: usize = 128;
const MATCHER_AGENT_MAX: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    IdleShell,
    Agent,
    Busy,
    Unknown,
}

impl Kind {
    /// As the renderer reads it.
    pub fn name(self) -> &'static str {
        match self {
            Kind::IdleShell => "idle-shell",
            Kind::Agent => "agent",
            Kind::Busy => "busy",
            Kind::Unknown => "unknown",
        }
    }
}

/// A user-declared agent: the binary it runs and the label it goes by.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Matcher {
    pub binary: String,
    pub agent: String,
}

/// Basename, lowercased, without a Windows executable suffix.
pub fn normalized_name(process: &str) -> Option<String> {
    let basename = process
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let stripped = EXECUTABLE_SUFFIXES
        .iter()
        .find_map(|suffix| basename.strip_suffix(suffix))
        .unwrap_or(&basename);
    (!stripped.is_empty()).then(|| stripped.to_string())
}

fn valid_matcher(value: &Value) -> Option<Matcher> {
    let binary = normalized_name(value.get("binary")?.as_str()?)?;
    let agent = value.get("agent")?.as_str()?.trim();
    let safe = binary.len() <= MATCHER_BINARY_MAX
        && binary
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._+~-".contains(&byte));
    // The length JavaScript would count.
    let length = agent.encode_utf16().count();
    (safe && length > 0 && length <= MATCHER_AGENT_MAX).then(|| Matcher {
        binary,
        agent: agent.to_string(),
    })
}

/// `validateAgentProcessMatchers`: the renderer's list is untrusted. The first
/// matcher for a binary is the one kept.
pub fn validate_matchers(value: &Value) -> Vec<Matcher> {
    let mut seen = HashSet::new();
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(valid_matcher)
        .filter(|matcher| seen.insert(matcher.binary.clone()))
        .collect()
}

/// The script an interpreter was asked to run: an npm-installed CLI shows as
/// `node ...\gemini`. Splits on whitespace alone, so a quoted interpreter path
/// with a space in it is not recognized; Electron has the same limit.
fn interpreted_entrypoint(command_line: &str) -> Option<String> {
    let tokens: Vec<&str> = command_line.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
    let mut executable = 0;
    if normalized_name(tokens[0]).as_deref() == Some("env") {
        executable = 1;
        while tokens
            .get(executable)
            .is_some_and(|token| token.starts_with('-') || token.contains('='))
        {
            executable += 1;
        }
    }
    let interpreter = normalized_name(tokens.get(executable)?)?;
    if !INTERPRETER_NAMES.contains(&interpreter.as_str()) {
        return None;
    }
    let script = tokens[executable + 1..]
        .iter()
        .find(|token| !token.starts_with('-'))?;
    normalized_name(script)
}

/// A command line is not argv: a quoted run stays one argument, anything else
/// ends at whitespace.
fn arguments(command_line: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut rest = command_line.trim_start();
    while let Some(first) = rest.chars().next() {
        let quoted = matches!(first, '"' | '\'')
            .then(|| rest[1..].find(first).map(|at| at + 2))
            .flatten();
        let end = quoted.unwrap_or_else(|| rest.find(char::is_whitespace).unwrap_or(rest.len()));
        found.push(&rest[..end]);
        rest = rest[end..].trim_start();
    }
    found
}

/// Whether a shell was started to run something rather than to be typed in.
fn shell_runs_command(shell: &str, command_line: &str) -> bool {
    let all = arguments(command_line);
    let args = all.get(1..).unwrap_or_default();
    if shell == "pwsh" || shell == "powershell" {
        // Deck starts PowerShell with -NoExit -Command to install its prompt.
        // That original process stays interactive afterwards.
        if args.iter().any(|arg| arg.eq_ignore_ascii_case("-noexit")) {
            return false;
        }
        return args.iter().any(|arg| {
            let Some(flag) = arg.strip_prefix('-') else {
                return true;
            };
            ["c", "command", "e", "enc", "encodedcommand", "f", "file"]
                .iter()
                .any(|name| flag.eq_ignore_ascii_case(name))
        });
    }
    let mut index = 0;
    while index < args.len() {
        let arg = args[index];
        // -s runs a script from stdin too.
        let cluster = arg
            .strip_prefix('-')
            .and_then(|flags| flags.split('-').next());
        if cluster.is_some_and(|flags| flags.contains(['c', 's'])) || arg == "--command" {
            return true;
        }
        if ["--rcfile", "--init-file", "-o", "+o", "-O", "+O"].contains(&arg)
            || (shell == "fish" && ["--init-command", "-C"].contains(&arg))
        {
            index += 2;
            continue;
        }
        if arg == "--" {
            return index + 1 < args.len();
        }
        if !arg.starts_with('-') && !arg.starts_with('+') {
            return true;
        }
        index += 1;
    }
    false
}

/// `classifyProcess`. A reading that failed never gets here: it rejects the
/// call instead. Electron also recognizes its own bash and fish bootstrap;
/// this host launches neither.
pub fn classify(
    process: Option<&str>,
    command_line: &str,
    matchers: &[Matcher],
    is_pane_shell: bool,
) -> (Kind, Option<String>) {
    let Some(name) = process.and_then(normalized_name) else {
        return (Kind::Unknown, None);
    };
    let entrypoint = interpreted_entrypoint(command_line);
    let built_in = |candidate: &str| ACTIVE_AGENT_IDS.iter().find(|id| **id == candidate);
    if let Some(agent) = built_in(&name).or_else(|| entrypoint.as_deref().and_then(built_in)) {
        return (Kind::Agent, Some(agent.to_string()));
    }
    let candidate = if INTERPRETER_NAMES.contains(&name.as_str()) {
        entrypoint.as_deref()
    } else {
        Some(name.as_str())
    };
    let declared = candidate
        .filter(|candidate| !SHELL_NAMES.contains(candidate))
        .and_then(|candidate| matchers.iter().find(|matcher| matcher.binary == candidate));
    if let Some(matcher) = declared {
        return (Kind::Agent, Some(matcher.agent.clone()));
    }
    if SHELL_NAMES.contains(&name.as_str())
        && is_pane_shell
        && !shell_runs_command(&name, command_line)
    {
        return (Kind::IdleShell, None);
    }
    (Kind::Busy, None)
}

/// The basename of a row's executable, as the renderer shows it.
fn process_name(row: &Row) -> Option<&str> {
    row.executable
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
}

pub struct Descendant<'a> {
    pub row: &'a Row,
    pub depth: usize,
}

/// Every process below `shell_pid`, breadth first. Windows recycles pids, so a
/// row older than its parent is not that parent's child, whatever it says.
pub fn descendants(rows: &[Row], shell_pid: u32) -> Vec<Descendant<'_>> {
    let Some(root) = rows.iter().find(|row| row.pid == shell_pid) else {
        return Vec::new();
    };
    let mut children: HashMap<u32, Vec<&Row>> = HashMap::new();
    for row in rows {
        children.entry(row.ppid).or_default().push(row);
    }
    let mut found = Vec::new();
    let mut visited = HashSet::from([shell_pid]);
    let mut queue = VecDeque::from([(root, 0)]);
    while let Some((parent, depth)) = queue.pop_front() {
        for &row in children.get(&parent.pid).into_iter().flatten() {
            if row.created < parent.created || !visited.insert(row.pid) {
                continue;
            }
            found.push(Descendant {
                row,
                depth: depth + 1,
            });
            queue.push_back((row, depth + 1));
        }
    }
    found
}

/// The process in front in a pane, or `None` when its shell is not in the
/// table. The shallowest agent wins, because an agent's own long-lived children
/// (MCP servers) sit below it; without an agent, the deepest process. Newer,
/// then the higher pid, breaks a tie.
pub fn foreground<'a>(rows: &'a [Row], shell_pid: u32, matchers: &[Matcher]) -> Option<&'a Row> {
    let shell = rows.iter().find(|row| row.pid == shell_pid)?;
    let below = descendants(rows, shell_pid);
    let is_agent =
        |row: &Row| classify(process_name(row), &row.command_line, matchers, true).0 == Kind::Agent;
    let agent = below
        .iter()
        .filter(|found| is_agent(found.row))
        .max_by_key(|found| (Reverse(found.depth), found.row.created, found.row.pid));
    let chosen = agent.or_else(|| {
        below
            .iter()
            .max_by_key(|found| (found.depth, found.row.created, found.row.pid))
    });
    Some(chosen.map_or(shell, |found| found.row))
}

/// What `pty_info` says of one pane (`buildPtyInfo`).
pub struct Found {
    pub process_id: Option<u32>,
    pub process: Option<String>,
    pub kind: Kind,
    pub agent: Option<String>,
}

pub fn pane(rows: &[Row], shell_pid: u32, matchers: &[Matcher]) -> Found {
    let Some(row) = foreground(rows, shell_pid, matchers) else {
        return Found {
            process_id: None,
            process: None,
            kind: Kind::Unknown,
            agent: None,
        };
    };
    let name = process_name(row);
    let (kind, agent) = classify(name, &row.command_line, matchers, row.pid == shell_pid);
    Found {
        process_id: Some(row.pid),
        process: name.map(str::to_string),
        kind,
        agent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const FIXTURE: &str = include_str!("../../tests/fixtures/classification.json");

    fn row(value: &Value) -> Row {
        let number = |key: &str| value[key].as_u64().unwrap();
        Row::new(
            number("pid") as u32,
            number("ppid") as u32,
            number("created"),
            value["executable"].as_str().unwrap(),
            value["commandLine"].as_str().unwrap(),
        )
    }

    #[test]
    fn the_shared_fixture_classifies_as_electron_does() {
        let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
        let shell_pid = fixture["shellPid"].as_u64().unwrap() as u32;
        let cases = fixture["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 12);
        for case in cases {
            let mut rows: Vec<Row> = case["below"].as_array().unwrap().iter().map(row).collect();
            if case["shellAbsent"] != true {
                rows.insert(0, row(&fixture["shell"]));
            }
            let matchers = validate_matchers(case.get("matchers").unwrap_or(&Value::Null));
            let found = pane(&rows, shell_pid, &matchers);
            assert_eq!(
                json!({
                    "processId": found.process_id,
                    "process": found.process,
                    "kind": found.kind.name(),
                    "agent": found.agent,
                }),
                case["expected"],
                "{}",
                case["name"]
            );
        }
    }

    #[test]
    fn unsafe_and_duplicate_matchers_are_dropped() {
        let kept = validate_matchers(&json!([
            { "binary": "/opt/bin/aider", "agent": "Aider" },
            { "binary": "aider", "agent": "Duplicate" },
            { "binary": "bad;name", "agent": "Unsafe" },
            { "binary": "goose", "agent": "" },
            null,
        ]));
        assert_eq!(
            kept,
            vec![Matcher {
                binary: "aider".into(),
                agent: "Aider".into()
            }]
        );
        assert!(validate_matchers(&json!("aider")).is_empty());
        assert!(validate_matchers(&json!([{ "binary": 1, "agent": "A" }])).is_empty());
        // A label is measured as JavaScript measures it, in UTF-16 units.
        let wide = "\u{1F600}".repeat(17);
        assert!(validate_matchers(&json!([{ "binary": "a", "agent": wide }])).is_empty());
        let long = "x".repeat(32);
        assert_eq!(
            validate_matchers(
                &json!([{ "binary": "b".repeat(128), "agent": format!(" {long} ") }])
            )[0]
            .agent,
            long
        );
        assert!(
            validate_matchers(&json!([{ "binary": "b".repeat(129), "agent": "A" }])).is_empty()
        );
    }

    fn classified(command: &str) -> Kind {
        let name = command.split(' ').next().unwrap();
        classify(Some(name), command, &[], true).0
    }

    #[test]
    fn a_shell_running_something_is_busy_and_its_bootstrap_is_not() {
        for busy in [
            "bash /workspace/build.sh",
            "bash -c 'while :; do :; done'",
            "sh -lc 'build'",
            "zsh -C /workspace/build.sh",
            "pwsh /workspace/build.ps1",
            "fish --command build",
            "pwsh -File build.ps1",
            "powershell -Command build",
        ] {
            assert_eq!(classified(busy), Kind::Busy, "{busy}");
        }
        for idle in [
            "bash --rcfile '/tmp/Deck Scripts/bashrc'",
            "zsh -l",
            "fish -l --init-command 'set -gx PATH /tmp/wrappers $PATH'",
            "pwsh -NoLogo -NoExit -Command \"function prompt {}\"",
        ] {
            assert_eq!(classified(idle), Kind::IdleShell, "{idle}");
        }
    }

    #[test]
    fn the_shallowest_agent_wins_and_a_plain_job_is_the_deepest_then_newest() {
        let shell = Row::new(10, 4, 1, "pwsh.exe", "pwsh.exe -NoExit");
        let job = |pid, ppid, created, name: &str| Row::new(pid, ppid, created, name, name);
        let name = |rows: &[Row]| foreground(rows, 10, &[]).unwrap().pid;
        // Two agents at one depth: the newer, then the higher pid.
        let rows = [
            shell.clone(),
            job(11, 10, 5, "claude.exe"),
            job(12, 10, 6, "codex.exe"),
            job(13, 10, 6, "amp.exe"),
            job(14, 11, 9, "claude.exe"),
        ];
        assert_eq!(name(&rows), 13);
        // No agent: depth outranks age. An equal creation date is still a child.
        let rows = [
            shell.clone(),
            job(11, 10, 9, "a.exe"),
            job(12, 10, 2, "b.exe"),
            job(13, 12, 2, "c.exe"),
        ];
        assert_eq!(name(&rows), 13);
        let pids: Vec<(u32, usize)> = descendants(&rows, 10)
            .iter()
            .map(|found| (found.row.pid, found.depth))
            .collect();
        assert_eq!(pids, [(11, 1), (12, 1), (13, 2)]);
        assert!(descendants(&rows, 99).is_empty());
        // A cycle of parent links ends.
        let rows = [shell, job(11, 10, 5, "a.exe"), job(10, 11, 6, "b.exe")];
        assert_eq!(descendants(&rows, 10).len(), 1);
    }

    #[test]
    fn a_row_falls_back_to_its_executable_for_a_command_line() {
        let found = Row::new(1, 0, 0, r"C:\bin\git.exe", "");
        assert_eq!(found.command_line, r"C:\bin\git.exe");
    }
}
