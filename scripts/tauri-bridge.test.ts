/**
 * The Rust host's page bridge (`src-tauri/src/bridge.js`), run the way the
 * webview runs it: as a script against a `window` that only has Tauri's IPC.
 */
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { createContext, runInContext } from "node:vm";

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const SOURCE = readFileSync(resolve(__dirname, "../src-tauri/src/bridge.js"), "utf8")
  .replaceAll("__DECK_INVOKABLE__", JSON.stringify(["spawn_shell", "write_pty"]))
  .replaceAll("__DECK_EVENTS__", JSON.stringify(["pty:output"]));

interface Call {
  readonly command: string;
  readonly args: Record<string, unknown>;
  readonly resolve: () => void;
}

interface Host {
  invoke(channel: string, payload?: unknown): Promise<unknown>;
}

function load() {
  const calls: Call[] = [];
  const window: Record<string, unknown> = {
    __TAURI_INTERNALS__: {
      invoke: (command: string, args: Record<string, unknown>) =>
        new Promise<unknown>((done) => {
          calls.push({ command, args, resolve: () => done({}) });
        }),
    },
  };
  createContext(
    Object.assign(window, {
      window,
      navigator: { userAgent: "test" },
      performance: { timeOrigin: 0 },
      console: { warn: () => {}, error: () => {} },
      MessageChannel,
      setTimeout: (task: () => void, ms: number) => setTimeout(task, ms),
      clearTimeout: (timer: ReturnType<typeof setTimeout>) => clearTimeout(timer),
    }),
  );
  runInContext(SOURCE, window);
  const emit = window.__deckHostEmit as (event: string, payload: unknown, bytes: number) => void;
  return {
    host: window.__deckHost as Host,
    output: (bytes: number) => emit("pty:output", { id: 3, data: "x" }, bytes),
    acks: () => calls.filter((call) => call.command === "deck_pty_ack"),
    calls,
  };
}

const settle = () => vi.advanceTimersByTimeAsync(0);

describe("the bridge's terminal acknowledgements", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("sends one at a time and carries what arrived meanwhile", async () => {
    const page = load();
    page.output(10);
    page.output(20);
    page.output(30);
    expect(page.acks().map((call) => call.args.bytes)).toEqual([10]);
    page.acks()[0]?.resolve();
    await settle();
    expect(page.acks().map((call) => call.args.bytes)).toEqual([10, 50]);
  });

  it("moves on when one is never answered, and ignores its late answer", async () => {
    const page = load();
    page.output(10);
    page.output(20);
    await vi.advanceTimersByTimeAsync(2_500);
    expect(page.acks().map((call) => call.args.bytes)).toEqual([10, 20]);
    page.output(40);
    // The abandoned call answering now must not start a second chain.
    page.acks()[0]?.resolve();
    await settle();
    expect(page.acks()).toHaveLength(2);
    page.acks()[1]?.resolve();
    await settle();
    expect(page.acks().map((call) => call.args.bytes)).toEqual([10, 20, 40]);
  });

  it("starts afresh after a silent one with nothing waiting", async () => {
    const page = load();
    page.output(10);
    await vi.advanceTimersByTimeAsync(5_000);
    page.output(7);
    expect(page.acks().map((call) => call.args.bytes)).toEqual([10, 7]);
  });
});

describe("the bridge's terminal input", () => {
  it("replaces a lone surrogate, which the host could not read at all", () => {
    const page = load();
    void page.host.invoke("write_pty", { id: 1, data: "a\ud800b\udc00 🚀" });
    expect(page.calls[0]?.args.payload).toEqual({
      id: 1,
      data: "a�b� 🚀",
    });
  });

  it("leaves other payloads alone", () => {
    const page = load();
    const payload = { cols: 80, rows: 24, cwd: null };
    void page.host.invoke("spawn_shell", payload);
    expect(page.calls[0]?.args.payload).toBe(payload);
  });
});
