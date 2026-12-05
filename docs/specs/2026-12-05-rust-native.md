# Rust native Deck

Status: in progress. Owner asked on 2026-12-05 for the whole project to move to native Rust,
coordinated across subagents under review, and told the session to proceed.

## Intent

Replace the Electron host and the Preact + xterm.js renderer with one Rust binary under
`native/`. The owner has not stated which quality they want improved; this spec therefore
holds the port to behaviour parity and records measurements instead of promising gains.

Non-goals: new product features, a migration of Electron settings (the cutover is a clean
install, as the Electron one was), and any change to what Electron ships before slice S9.

## Approaches

| Approach | Trade-off | Verdict |
| --- | --- | --- |
| Fully native UI (egui), grown from the owner's `native/` spike | Rewrites about 170k lines of non-test TS and CSS; terminal parity, IME and the design system must be rebuilt | **Chosen** by the coordinating session: it follows the direction of the owner's spike |
| Rust host, keep the Preact + xterm.js webview (Tauri again) | About 30k lines to port and `v0.12.3`-era Rust to reuse; still a webview | Not chosen; the owner can still redirect to it |
| Rust modules inside Electron | Keeps Chromium and adds a second toolchain | Rejected, as in the 2026-08-11 Electron design |

## Constraints that survive the port

- Auto-update is a release requirement. The first Rust release is installed by the Electron
  build, so S9 must prove that hand-over before any cutover.
- Analytics stays mandatory, always on, with its disclosure
  ([telemetry.md](../internals/telemetry.md)).
- Windows ships unsigned.
- A store that cannot be read is write-locked.
- English only (R1).

## Reuse

The Tauri host removed in `54eb17c4` is readable at `54eb17c4~1:src-tauri/src/`.

| Old file | Slice |
| --- | --- |
| `pty.rs`, `shell_integration.rs`, `platform/windows/shell.rs`, `platform/windows/job_object.rs` | S1, S4 |
| `info.rs`, `platform/macos.rs`, `platform/windows/{process_snapshot,process_identity,command_line,agent_discovery}.rs`, `agents.rs` | S4 |
| `settings_merge.rs`, `migrate.rs` | S3 |
| `coordinator.rs`, `window_lifecycle.rs`, `window_close.rs`, `quit_flow.rs`, `pane_census.rs` | S7 |
| `usage/` | S8 |
| `links.rs`, `prompt_assets.rs`, `images.rs` | S8 |

It is two months or more behind `electron/`: port from `electron/` for behaviour and borrow
the Rust for the platform calls.

## Queue

The first row not `Done` is the next work. Each slice gets its own local plan.

| Slice | Content | Status |
| --- | --- | --- |
| S1 | Terminal core: VT engine, PTY session, cell rendering, input, IME, selection, clipboard, scrollback | Built and reviewed; waiting on the owner's IME check |
| S2 | Split tree, panes, tabs, keyboard actions, with the semantics of `src/lib/split-tree.ts` | Not started |
| S3 | JSON stores and settings, write lock on unreadable files | Not started |
| S4 | Process classification, agent detection, shell bootstrap and wrappers, pane phase | Not started |
| S5 | Git, worktrees, the navigation rail | Not started |
| S6 | Design tokens and themes in Rust, shell chrome, settings surface | Not started |
| S7 | Multiple windows, close and quit census, session journal and restore | Not started |
| S8 | Files, editor, markdown, links, usage, telemetry, accounts, agent control, dev servers, browser tab | Not started |
| S9 | Updater hand-over and release pipeline | Not started, owner stop |
| S10 | Cutover and removal of `electron/` and `src/` | Not started, owner stop |

S1 and S2 run serially. S3, S4, S5 and S8 may run in parallel, one worktree each, once S2 has
fixed the crate's module boundaries. S8 is split into several plans before it starts.

## Gate before S2

The owner types Vietnamese (Telex) in the S1 release build. S2 is not planned until that
passes: if composition does not work in egui on Windows, the framework choice is reopened.

## S1 acceptance

On Windows: a real PowerShell pane renders 16, 256 and 24-bit colour, bold, italic,
underline, inverse and wide characters; keeps 10,000 lines of scrollback; sends modified
arrows, function keys, Alt chords and control chords as xterm does; answers device status
queries; supports IME composition (Vietnamese Telex and a CJK method), mouse selection,
copy, bracketed paste and resize; and `cargo test` and `cargo clippy -D warnings` are clean.

Mouse reporting to applications, hyperlinks, search and font settings are later work and are
reported as gaps, not silently dropped.

## Operating contract

This contract authorizes, without asking again:

- new Cargo dependencies and build configuration inside `native/`;
- PTY ownership, layout, close/quit and window design inside `native/`;
- expressing the design-language invariants in Rust inside `native/`;
- subagents, one writer per checkout, with a review of every task before the next.

Hard stops that need the owner:

- any change under `electron/` or `src/`;
- release, updater, signing, version or CI configuration (S9);
- removing Electron (S10);
- pushing, merging into `main`, or publishing anything.

## Verification

Each task runs `cargo fmt --check`, `cargo test` and
`cargo clippy --all-targets -- -D warnings` in `native/`. The pre-push hook and the
`test-deck-app` Playwright recipe cover only the Electron app and prove nothing about this
binary. IME, rendering quality and clipboard need a person at the window; until that is done
they are reported as unverified.
