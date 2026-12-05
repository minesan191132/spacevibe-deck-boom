# Deck native (Rust)

A native port of SpaceVibe Deck, built on egui. Slice S1 is the terminal core: a shell in a PTY,
drawn as a cell grid. It does not share code or state with the Electron app.

## Run

From `native/`:

```sh
cargo run              # debug build
cargo run --release    # what the owner should judge typing and rendering on
cargo test
```

The app opens with one terminal. **New terminal** adds a column. Closing the window while
terminals are open asks for confirmation.

Gates: `cargo fmt --check`, `cargo test`, `cargo clippy --all-targets -- -D warnings`, and
`cargo check --target x86_64-unknown-linux-gnu --all-targets`. The last one needs
`rustup target add x86_64-unknown-linux-gnu`.

## What S1 covers

- **Shell.** `pwsh.exe`, falling back to `powershell.exe` on Windows; `$SHELL -l` on Unix. It
  runs in a PTY with `TERM=xterm-256color` and 10,000 lines of scrollback.
- **Emulator.** `alacritty_terminal` handles the escape sequences. It answers cursor and
  device queries, and colour queries (OSC 4, 10, 11, 12) from the Deck Dark palette.
- **Drawing.**
  - Per-cell backgrounds and glyphs on a fixed grid. A wide character spans two cells.
  - Underline, strikeout, inverse, dim, italic (slanted by the layout), and a faked bold.
  - A block cursor, hollow when the pane is unfocused. Underline and beam cursors are drawn
    too.
- **Colours.** Deck Dark, the default theme in `src/settings/built-in-themes.ts`. Colours 16
  to 255 follow xterm.
- **Fonts.** Cascadia Mono, else Consolas. The CJK fallback is Microsoft YaHei, Yu Gothic,
  Malgun Gothic or SimSun, whichever is found first. On other systems egui's own fonts are
  used.
- **Keyboard.**
  - xterm encodings for keys, including application cursor mode.
  - Bracketed paste. A pasted end marker is removed.
  - Ctrl+C copies when text is selected and clears the selection, so the next Ctrl+C
    interrupts. Without a selection it sends `^C`.
  - Ctrl+Shift+C only copies: it never sends `^C` and keeps the selection.
  - Ctrl+V pastes. Ctrl+X sends `^X`.
  - Shift+Enter sends `ESC CR`, a newline in Claude Code and other agent prompts, as in the
    Electron app.
  - Ctrl with `@`, `^`, `_`, `/`, `?` or a digit sends xterm's code. Ctrl+Minus counts as
    Ctrl+_, which is how egui delivers Ctrl+_ on a US layout.
  - AltGr characters arrive as text only, with no control code.
- **Input methods.**
  - The input method is enabled for the focused pane, and its window is placed at the
    terminal cursor, even when the program has hidden that cursor.
  - The composing text is drawn inline at the cursor. Only the committed text is sent.
  - Keys pressed during a composition are not sent to the shell.
  - The window has one composition. If the focus moves to another pane in the middle of one,
    the commit goes to the pane focused when it arrives.
  - Unikey and EVKey, which send a Backspace and then the composed character, are handled as
    ordinary input.
- **Mouse.**
  - Drag to select.
  - The wheel scrolls the scrollback. On the alternate screen it sends arrow keys instead.
  - Typing scrolls back to the bottom.
- **Panes.** Each pane takes the size of its column. When the app quits, all sessions are
  closed in parallel.

## Known gaps

- No mouse reporting to programs: mouse modes 1000, 1002, 1006 and the rest.
- No real bold or italic faces. Bold is drawn twice, one pixel apart; italic is slanted
  regular.
- Nerd Font icons and Powerline symbols show as boxes. Only the fonts listed above are loaded.
- Colours a program sets with OSC 4, 10 or 11 are reported back when queried, but not drawn.
- No cell-size query (CSI 14t), no hyperlinks, no blinking.
- egui turns some keys into clipboard events on Windows:
  - Shift+Delete arrives as Cut and sends `^X`.
  - Ctrl+Insert arrives as Copy, the same event as Ctrl+C. With a selection it copies and
    clears it; without one it sends `^C`.
  - Shift+Insert arrives as Paste.
  - Ctrl+V with an empty clipboard sends nothing. A terminal would send `^V`.
- AltGr typed as left Ctrl+Alt sends a control code instead of the character (German
  Ctrl+Alt+Q sends `ESC ^Q`, not `@`). Winit only removes Ctrl and Alt while the right Alt key is
  held, and egui-winit drops the text of any key pressed with Ctrl. The right Alt key works.
- Copy, Cut and Paste are handled during an input-method composition too; other keys are not.
- The UI cannot be zoomed from the keyboard: egui's Ctrl+Plus and Ctrl+Minus zoom is off so that
  those keys reach the program.
- A preedit is drawn as one run of text. It is not split onto grid cells.
- Each cell's glyph is laid out separately every frame. A very large pane may need run-based
  layout.
- No search in the scrollback.
- No font settings: the face and the 14-point size are fixed.
- An input method that delivers text as a bare `WM_CHAR`, with no key-down message before it,
  loses that text: winit 0.30 drops such a message as "probably IME". Composition results
  arrive as commits and are not affected. Unikey and EVKey send a key-down first.
- Panes cannot be closed one at a time, and nothing is saved between runs.

## Manual checks not yet done

None of these has been observed on a real keyboard or screen. The owner should run them on
the release build before S2:

- [ ] Typing Vietnamese with the Windows Vietnamese Telex input method:
  - The preedit shows at the cursor and the candidate window sits beside it.
  - Committing sends the word once.
  - Backspace and Enter during the composition are not sent to the shell.
- [ ] The same with Unikey or EVKey, in Telex and VNI.
- [ ] The same inside a full-screen program that hides the cursor, such as Claude Code.
- [ ] In Claude Code: Shift+Enter adds a line, Ctrl+_ undoes, Ctrl+C after a copy interrupts.
- [ ] Italic text (`printf '\e[3mitalic\e[0m'`) stays inside its cells.
- [ ] AltGr characters on a layout that has AltGr, such as German `@` and `€`.
- [ ] Copy and paste:
  - Ctrl+C with a selection copies it, and without one it interrupts `ping -t localhost`.
  - Ctrl+V pastes a multi-line text as one bracketed paste in PSReadLine.
- [ ] Combining marks (`e` followed by U+0301 and U+0323) stack on their base character in
  Cascadia Mono and in Consolas. The two fonts are handled differently; see
  `paint_glyphs` in `src/ui/view.rs`.
- [ ] Wheel scrolling in the shell and in `less` or `vim`, and drag selection across
  scrolled history.
- [ ] Quit with three busy panes closes within a few seconds and leaves no `pwsh.exe` behind.
- [ ] Display scaling at 125% and 150% shows no seams between cell backgrounds.
