/**
 * Whether this host can mount the `deck` control routes.
 *
 * Not `hooksSupported()`: that gate also decides whether Claude, Codex and opencode get hook
 * scripts, and none ships for Windows. The control routes need no hook script, only a way to tell
 * which pane a caller sits in, and Windows has one (windows-caller.ts).
 */
import { hooksSupported } from "../agent-hooks/hooks-supported";

export function controlSupported(platform: NodeJS.Platform = process.platform): boolean {
  return hooksSupported(platform) || platform === "win32";
}
