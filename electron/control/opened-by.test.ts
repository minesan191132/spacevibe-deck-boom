import { describe, expect, it } from "vitest";
import { createOpenedBy } from "./opened-by";

const COORDINATOR = 1;
const WORKER = 2;
const STRANGER = 3;

function table() {
  const openedBy = createOpenedBy();
  openedBy.record(WORKER, COORDINATOR);
  return openedBy;
}

describe("opened-by scope table", () => {
  it("lets the opener send to, read, wait on and close the pane it opened", () => {
    const openedBy = table();
    for (const command of ["send", "read", "wait", "close"]) {
      expect(openedBy.mayAct(COORDINATOR, WORKER, command)).toBe(true);
    }
  });

  it("lets a pane read and wait on itself but never send to or close itself", () => {
    const openedBy = table();
    expect(openedBy.mayAct(COORDINATOR, COORDINATOR, "read")).toBe(true);
    expect(openedBy.mayAct(COORDINATOR, COORDINATOR, "wait")).toBe(true);
    expect(openedBy.mayAct(COORDINATOR, COORDINATOR, "send")).toBe(false);
    expect(openedBy.mayAct(COORDINATOR, COORDINATOR, "close")).toBe(false);
  });

  it("refuses a pane nobody here opened, and a worker acting on its opener", () => {
    const openedBy = table();
    for (const command of ["send", "read", "wait", "close"]) {
      expect(openedBy.mayAct(COORDINATOR, STRANGER, command)).toBe(false);
      expect(openedBy.mayAct(STRANGER, WORKER, command)).toBe(false);
      expect(openedBy.mayAct(WORKER, COORDINATOR, command)).toBe(false);
    }
  });

  it("refuses any command it does not scope", () => {
    const openedBy = table();
    for (const command of ["list", "open", "worktree", "", "SEND"]) {
      expect(openedBy.mayAct(COORDINATOR, WORKER, command)).toBe(false);
      expect(openedBy.mayAct(COORDINATOR, COORDINATOR, command)).toBe(false);
    }
  });

  it("forgets a record when the child ends", () => {
    const openedBy = table();
    openedBy.forget(WORKER);
    expect(openedBy.openedBy(COORDINATOR, WORKER)).toBe(false);
    expect(openedBy.mayAct(COORDINATOR, WORKER, "close")).toBe(false);
  });

  it("forgets every child when the opener ends, so a reused id inherits nothing", () => {
    const openedBy = table();
    openedBy.record(STRANGER, COORDINATOR);
    openedBy.forget(COORDINATOR);
    expect(openedBy.mayAct(COORDINATOR, WORKER, "send")).toBe(false);
    expect(openedBy.mayAct(COORDINATOR, STRANGER, "send")).toBe(false);
  });

  it("does not let a pane record itself as its own child", () => {
    const openedBy = createOpenedBy();
    openedBy.record(COORDINATOR, COORDINATOR);
    expect(openedBy.mayAct(COORDINATOR, COORDINATOR, "send")).toBe(false);
  });

  it("moves a pane to its new opener when an id is recorded again", () => {
    const openedBy = table();
    openedBy.record(WORKER, STRANGER);
    expect(openedBy.mayAct(COORDINATOR, WORKER, "send")).toBe(false);
    expect(openedBy.mayAct(STRANGER, WORKER, "send")).toBe(true);
  });
});

describe("opened-by team scope (ORC26)", () => {
  const TEAMMATE = 4;
  const OTHER_TAB = 5;
  const tabs = new Map<number, number>([
    [COORDINATOR, 1],
    [WORKER, 1],
    [TEAMMATE, 1],
    [OTHER_TAB, 2],
  ]);
  const team = () => {
    const openedBy = createOpenedBy({
      sharesTab: (caller, target) => {
        const tab = tabs.get(caller);
        return tab !== undefined && tab === tabs.get(target);
      },
    });
    openedBy.record(WORKER, COORDINATOR);
    return openedBy;
  };

  it("lets a pane that nobody opened send to, read and wait on a pane in its own tab", () => {
    const openedBy = team();
    for (const command of ["send", "read", "wait"]) {
      expect(openedBy.mayAct(COORDINATOR, TEAMMATE, command)).toBe(true);
    }
  });

  it("never lets a teammate be closed, and never reaches into another tab", () => {
    const openedBy = team();
    expect(openedBy.mayAct(COORDINATOR, TEAMMATE, "close")).toBe(false);
    for (const command of ["send", "read", "wait", "close"]) {
      expect(openedBy.mayAct(COORDINATOR, OTHER_TAB, command)).toBe(false);
    }
  });

  it("follows a pane that is dragged to another tab, read at request time", () => {
    const openedBy = team();
    tabs.set(TEAMMATE, 2);
    expect(openedBy.mayAct(COORDINATOR, TEAMMATE, "send")).toBe(false);
    tabs.set(TEAMMATE, 1);
    expect(openedBy.mayAct(COORDINATOR, TEAMMATE, "send")).toBe(true);
  });

  it("gives a pane that was itself opened through deck no team scope: one level deep", () => {
    const openedBy = team();
    for (const command of ["send", "read", "wait", "close"]) {
      expect(openedBy.mayAct(WORKER, TEAMMATE, command)).toBe(false);
      expect(openedBy.mayAct(WORKER, COORDINATOR, command)).toBe(false);
    }
  });

  it("still refuses a send to itself", () => {
    expect(team().mayAct(COORDINATOR, COORDINATOR, "send")).toBe(false);
  });

  it("keeps a worker without team scope after its coordinator is gone", () => {
    const openedBy = team();
    openedBy.forget(COORDINATOR);
    for (const command of ["send", "read", "wait"]) {
      expect(openedBy.mayAct(WORKER, TEAMMATE, command)).toBe(false);
    }
  });
});
