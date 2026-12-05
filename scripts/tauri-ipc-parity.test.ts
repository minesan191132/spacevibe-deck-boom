import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { EVENTS, INVOKABLE_CHANNELS } from "../electron/ipc/channels";

/**
 * The Rust host's closed channel set is a copy of the Electron table, written
 * out by hand in `src-tauri/src/channels.rs`. Nothing else ties the two: the
 * renderer only ever names channels from the Electron table, so a name missing
 * on the Rust side would reject at runtime as "unknown" with every other gate
 * green. This reads the Rust source as text, because the crate has no way to
 * export its constants to Node.
 */

const CHANNELS_RS = join(__dirname, "..", "src-tauri", "src", "channels.rs");

/** The string literals of `pub const <NAME>: &[&str] = &[ ... ];`. */
function rustList(source: string, name: string): string[] {
  const match = new RegExp(`pub const ${name}: &\\[&str\\] = &\\[([^\\]]*)\\];`).exec(source);
  if (match === null) {
    throw new Error(`channels.rs declares no ${name}`);
  }
  return [...match[1]!.matchAll(/"([^"]+)"/g)].map((literal) => literal[1]!);
}

describe("Tauri host channel parity", () => {
  const source = readFileSync(CHANNELS_RS, "utf8");
  const invokable = rustList(source, "INVOKABLE");
  const ported = rustList(source, "PORTED");
  const events = rustList(source, "EVENTS");

  it("lists exactly the channels the Electron preload lets through", () => {
    expect(new Set(invokable).size).toBe(invokable.length);
    expect([...invokable].sort()).toEqual([...INVOKABLE_CHANNELS].sort());
  });

  it("ports only channels that are invokable", () => {
    expect(new Set(ported).size).toBe(ported.length);
    expect(ported.filter((channel) => !INVOKABLE_CHANNELS.has(channel))).toEqual([]);
  });

  it("lists exactly the events the Electron main process emits", () => {
    expect(new Set(events).size).toBe(events.length);
    expect([...events].sort()).toEqual(Object.values(EVENTS).sort());
  });
});
