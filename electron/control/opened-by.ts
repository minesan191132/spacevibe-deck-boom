/**
 * Which pane opened which: the scope table behind `send`, `read`, `wait` and `close`
 * (spec 2026-11-03-agent-orchestration, ORC6-7, ORC26).
 *
 * A coordinator may act on the panes it opened through `deck pane open`, and read or wait on
 * itself. Since ORC26 it may also `send` to, `read` and `wait` on every other pane in its own
 * tab: the tab is the team the user grouped, so a coordinator can hand a task to a teammate that
 * is already there instead of opening another pane. `close` stays with the panes it opened. A
 * pane that was itself opened through `deck` never gets the team scope: orchestration is one
 * level deep, so a worker cannot type into its siblings or its coordinator. No pane may close or
 * type into itself. The record is plain data in main and dies with either pane.
 */

/** The commands that take a target pane and are scoped by this table. */
const SCOPED_COMMANDS = ["read", "wait", "send", "close"] as const;
export type ScopedCommand = (typeof SCOPED_COMMANDS)[number];

/** The commands that may also target the caller's own pane. */
const SELF_COMMANDS: readonly string[] = ["read", "wait"];

/** The commands a coordinator may also run on a teammate in its own tab (ORC26). */
const TEAM_COMMANDS: readonly string[] = ["read", "wait", "send"];

export interface OpenedByOptions {
  /** Whether two panes sit in the same tab right now; read at request time, never cached. */
  readonly sharesTab?: (callerPaneId: number, targetPaneId: number) => boolean;
}

export interface OpenedBy {
  /** Remember that `openerPaneId` opened `childPaneId`. A pane never opens itself. */
  record(childPaneId: number, openerPaneId: number): void;
  /** Drop every record the pane appears in, as child or as opener. */
  forget(paneId: number): void;
  /** Whether `callerPaneId` opened `targetPaneId`. */
  openedBy(callerPaneId: number, targetPaneId: number): boolean;
  /** Whether the caller may run `command` on the target; false for any command not scoped here. */
  mayAct(callerPaneId: number, targetPaneId: number, command: string): boolean;
}

export function createOpenedBy(options: OpenedByOptions = {}): OpenedBy {
  const openerOf = new Map<number, number>();
  /**
   * Panes that were themselves opened through `deck`, until they end. Separate from `openerOf`
   * because the opener's end erases its records, and an orphaned worker must not become a
   * coordinator with team scope the moment its coordinator closes.
   */
  const deckOpened = new Set<number>();
  const openedBy = (callerPaneId: number, targetPaneId: number): boolean =>
    openerOf.get(targetPaneId) === callerPaneId;
  return {
    record(childPaneId, openerPaneId) {
      if (childPaneId === openerPaneId) return;
      openerOf.set(childPaneId, openerPaneId);
      deckOpened.add(childPaneId);
    },
    forget(paneId) {
      openerOf.delete(paneId);
      deckOpened.delete(paneId);
      for (const [child, opener] of openerOf) {
        if (opener === paneId) openerOf.delete(child);
      }
    },
    openedBy,
    mayAct(callerPaneId, targetPaneId, command) {
      if (!(SCOPED_COMMANDS as readonly string[]).includes(command)) return false;
      if (callerPaneId === targetPaneId) return SELF_COMMANDS.includes(command);
      if (openedBy(callerPaneId, targetPaneId)) return true;
      return (
        TEAM_COMMANDS.includes(command) &&
        !deckOpened.has(callerPaneId) &&
        options.sharesTab?.(callerPaneId, targetPaneId) === true
      );
    },
  };
}
