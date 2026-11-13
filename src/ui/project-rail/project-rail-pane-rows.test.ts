import { describe, expect, it, vi } from "vitest";
import type { RailCardShell } from "../agent-rail-card-model";
import type { RailItem } from "../rail-view-model";
import { rowCommands, type RailRowDeps } from "./project-rail-commands";
import { isRailItemFocused, selectRailItem } from "./project-rail-model";

// A shell that is one pane of a tab holding other panes names that pane, not its tab: pressing it
// focuses the pane and its close closes the pane, so the tab survives while another pane is open.
const paneShell: RailCardShell = {
  kind: "shell",
  key: "shell-pane:5",
  tabIndex: 2,
  active: true,
  paneId: 5,
  focused: true,
  label: "Shell",
};
const tabShell: RailCardShell = {
  kind: "shell",
  key: "shell:9",
  tabIndex: 3,
  active: true,
  label: "Shell",
};

const itemOf = (entry: RailCardShell): RailItem =>
  ({
    id: entry.key,
    title: entry.label,
    status: "idle",
    confidence: "unknown",
    changedAt: 0,
    entry,
    checkout: { path: "/w/api", branch: "main", labelled: true },
  }) as unknown as RailItem;

describe("rows for a pane that runs no agent", () => {
  it("focuses the pane when the row is pressed, and the tab only for a bare shell tab", () => {
    const selection = { onFocusPane: vi.fn(), onSelectTab: vi.fn() };
    selectRailItem(itemOf(paneShell), selection);
    expect(selection.onFocusPane).toHaveBeenCalledExactlyOnceWith(2, 5);
    expect(selection.onSelectTab).not.toHaveBeenCalled();

    selection.onFocusPane.mockClear();
    selectRailItem(itemOf(tabShell), selection);
    expect(selection.onSelectTab).toHaveBeenCalledExactlyOnceWith(3);
    expect(selection.onFocusPane).not.toHaveBeenCalled();
  });

  it("reads the keyboard mark off the pane for a pane row, and off the tab otherwise", () => {
    expect(isRailItemFocused(itemOf({ ...paneShell, active: true, focused: false }))).toBe(false);
    expect(isRailItemFocused(itemOf({ ...paneShell, active: false, focused: true }))).toBe(true);
    expect(isRailItemFocused(itemOf({ ...tabShell, active: true }))).toBe(true);
  });

  it("closes the pane for a pane row and the tab for a bare shell tab", () => {
    const deps = { onClosePane: vi.fn(), onCloseTab: vi.fn() } as unknown as RailRowDeps;
    rowCommands(itemOf(paneShell), deps).close();
    expect(deps.onClosePane).toHaveBeenCalledExactlyOnceWith(2, 5);
    expect(deps.onCloseTab).not.toHaveBeenCalled();

    rowCommands(itemOf(tabShell), deps).close();
    expect(deps.onCloseTab).toHaveBeenCalledExactlyOnceWith(3);
  });
});
