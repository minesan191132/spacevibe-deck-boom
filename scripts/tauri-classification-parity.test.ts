import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { buildPtyInfo } from "../electron/pty/info";
import type { AgentProcessMatcher } from "../electron/platform/classify";
import * as windows from "../electron/platform/windows";
import { ACTIVE_AGENT_IDS } from "../src/lib/agents/agent-registry";

/**
 * The Rust host classifies panes with a hand-written port of the Electron
 * rules. One fixture is read by both sides: here against `buildPtyInfo` with
 * the Windows platform, and by `cargo test` against the port, so an expected
 * value that drifts from Electron fails in this file.
 */

const CRATE = join(__dirname, "..", "src-tauri");

interface Process {
  readonly pid: number;
  readonly ppid: number;
  readonly created: number;
  readonly executable: string;
  readonly commandLine: string;
}

interface Case {
  readonly name: string;
  readonly matchers?: readonly AgentProcessMatcher[];
  readonly shellAbsent?: boolean;
  readonly below: readonly Process[];
  readonly expected: Record<string, unknown>;
}

const fixture = JSON.parse(
  readFileSync(join(CRATE, "tests", "fixtures", "classification.json"), "utf8"),
) as { readonly shellPid: number; readonly shell: Process; readonly cases: readonly Case[] };

/** Through the real snapshot parser, so rows have the shape Electron builds. */
function rows(processes: readonly Process[]): windows.WindowsProcessRow[] {
  return windows.parseProcessTable(
    processes
      .map((p) =>
        JSON.stringify({
          p: p.pid,
          pp: p.ppid,
          c: p.created,
          n: p.executable,
          e: p.executable,
          l: p.commandLine,
        }),
      )
      .join("\n"),
  );
}

describe("Tauri host classification parity", () => {
  it.each(fixture.cases.map((entry) => [entry.name, entry] as const))("%s", (_name, entry) => {
    const table = rows(entry.shellAbsent ? entry.below : [fixture.shell, ...entry.below]);
    const [info] = buildPtyInfo(
      [{ id: 1, pid: fixture.shellPid, ttyName: "", cwd: null }],
      table,
      new Map(),
      windows,
      entry.matchers ?? [],
    );
    const { processId, process, kind, agent } = info!;
    expect({ processId, process, kind, agent }).toEqual(entry.expected);
  });

  it("lists exactly the active agents, in order", () => {
    const source = readFileSync(join(CRATE, "src", "process", "classify.rs"), "utf8");
    const match = /pub const ACTIVE_AGENT_IDS: &\[&str\] = &\[([^\]]*)\];/.exec(source);
    expect(match).not.toBeNull();
    const rust = [...match![1]!.matchAll(/"([^"]+)"/g)].map((literal) => literal[1]!);
    expect(rust).toEqual([...ACTIVE_AGENT_IDS]);
    expect(rust).not.toContain("crush");
    expect(rust).not.toContain("cursor-agent");
  });
});
