/**
 * Who is calling `deck` on Windows, where a pane has no tty.
 *
 * On macOS the caller proves it sits in a pane by the tty its process holds. A Windows pane has
 * none, so the shim reports the Windows pids of itself and of every ancestor its Git Bash knows
 * (`/proc/<pid>/winpid`, walked up through `/proc/<pid>/ppid`), and main accepts the call when
 * ANY of them is a descendant of the pane's shell in a fresh process snapshot.
 *
 * Why a list and not the shim's own parent chain: a bash that forks leaves the script with a
 * Windows parent pid that is already dead, so the chain from the script breaks above it in five
 * of the six shapes measured on 2026-11-12 (`bash -c` with and without a trailing command,
 * `-lc`, a subshell, `&&`, a nested script). MSYS keeps the logical chain, so the shim sends it.
 *
 * Threat model, the same as the tty check's: an honest shim run outside the pane is refused
 * (its ancestors lead to some other terminal). The shim is not trusted to be honest, so this is
 * not a defence against a process that forges the header with the pane shell's own pid; the
 * pane token is still the credential. Known limit: Windows reuses pids, and `collectDescendants`
 * bounds that only by requiring a child to be no older than its parent.
 */
import { collectDescendants, type WindowsProcessRow } from "../platform/windows";

/** The header the Windows shim sends in place of `X-Deck-Tty`. */
export const HEADER_WINPID = "x-deck-winpid";
/** Ancestors the shim reports at most; a longer list is refused rather than truncated. */
export const MAX_WINPID_CANDIDATES = 16;

/** Positive integers separated by commas, nothing else. Null when the header is unusable. */
export function parseWinPids(header: string | undefined): readonly number[] | null {
  const text = header?.trim() ?? "";
  if (!/^[1-9][0-9]{0,9}(,[1-9][0-9]{0,9})*$/.test(text)) {
    return null;
  }
  const pids = text.split(",").map(Number);
  return pids.length <= MAX_WINPID_CANDIDATES && pids.every(Number.isSafeInteger) ? pids : null;
}

/**
 * True when one of `candidates` runs below `shellPid` in `rows`.
 *
 * The shell itself does not count: a caller is something the shell started. A candidate missing
 * from the snapshot (a process that already exited) is simply not a descendant.
 */
export function callerInPane(
  rows: readonly WindowsProcessRow[],
  shellPid: number,
  candidates: readonly number[],
): boolean {
  if (candidates.length === 0) {
    return false;
  }
  const below = new Set(collectDescendants(rows, shellPid).map(({ row }) => row.pid));
  return candidates.some((pid) => below.has(pid));
}
