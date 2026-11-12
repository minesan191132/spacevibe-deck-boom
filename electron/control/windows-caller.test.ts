import { describe, expect, it } from "vitest";
import type { WindowsProcessRow } from "../platform/windows";
import { MAX_WINPID_CANDIDATES, callerInPane, parseWinPids } from "./windows-caller";

function row(pid: number, ppid: number, creationDate: number): WindowsProcessRow {
  return {
    pid,
    pgid: ppid,
    tpgid: -1,
    tty: "",
    args: `proc-${pid}`,
    ppid,
    creationDate,
    executable: `proc-${pid}.exe`,
  };
}

// pane shell 100 > bash 200 > the deck script 300; an unrelated terminal 900 > bash 910 > 920.
const TABLE = [
  row(100, 1, 1_000),
  row(200, 100, 2_000),
  row(300, 200, 3_000),
  row(900, 1, 1_500),
  row(910, 900, 2_500),
  row(920, 910, 3_500),
];

describe("parseWinPids", () => {
  it("reads comma-separated positive integers", () => {
    expect(parseWinPids("4120")).toEqual([4120]);
    expect(parseWinPids(" 4120,3304,12 ")).toEqual([4120, 3304, 12]);
  });

  it("refuses anything else and a list longer than the shim ever sends", () => {
    for (const bad of [undefined, "", "0", "1,", ",1", "1;2", "abc", "1.5", "99999999999"]) {
      expect(parseWinPids(bad)).toBeNull();
    }
    expect(parseWinPids(Array(MAX_WINPID_CANDIDATES).fill("7").join(","))).toHaveLength(
      MAX_WINPID_CANDIDATES,
    );
    expect(
      parseWinPids(
        Array(MAX_WINPID_CANDIDATES + 1)
          .fill("7")
          .join(","),
      ),
    ).toBeNull();
  });
});

describe("callerInPane", () => {
  it("accepts a caller below the pane's shell", () => {
    expect(callerInPane(TABLE, 100, [300])).toBe(true);
  });

  it("accepts when only a later ancestor in the list is alive and below the shell", () => {
    // The script's own parent exited (pid 250 is not in the table); its bash ancestor did not.
    expect(callerInPane(TABLE, 100, [250, 200])).toBe(true);
  });

  it("refuses a caller whose parents all exited", () => {
    expect(callerInPane(TABLE, 100, [250, 260])).toBe(false);
  });

  it("refuses a process that belongs to another terminal", () => {
    expect(callerInPane(TABLE, 100, [920, 910, 900])).toBe(false);
  });

  it("does not count the shell itself as its own caller", () => {
    expect(callerInPane(TABLE, 100, [100])).toBe(false);
  });

  it("refuses a pid that was reused: a child older than the shell's recorded child chain", () => {
    // Pid 500 claims parent 200 but started BEFORE 200 did, so it is a stranger that inherited
    // the number; collectDescendants drops it.
    const reused = [...TABLE, row(500, 200, 1_800)];
    expect(callerInPane(reused, 100, [500])).toBe(false);
  });

  it("refuses when the shell is gone from the table or no pid was reported", () => {
    expect(callerInPane(TABLE, 555, [300])).toBe(false);
    expect(callerInPane(TABLE, 100, [])).toBe(false);
  });
});
