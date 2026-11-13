import { useEffect, useRef } from "preact/hooks";
import { Input } from "../controls/input";
import { MAX_TAB_NAME_LENGTH } from "../../terminal/tabs-store";

export interface ProjectRailRenameFieldProps {
  /** The tab's own name; empty while it is unnamed. */
  readonly initial: string;
  /** What the row shows while the tab has no name. */
  readonly placeholder: string;
  readonly onCommit: (name: string | null) => void;
  readonly onCancel: () => void;
}

/**
 * The in-place rename field (LAY-2), the shipped one's contract on the `Input` control:
 * Enter commits, Esc cancels, an empty name commits `null` (back to the default title) and
 * blur commits, so pressing elsewhere never loses a typed name. Its keys stop here: Esc and
 * Enter must reach neither the terminal nor a global handler. An input method that is composing
 * (Vietnamese Telex, Chinese, Japanese) owns Enter and Esc, so they are left to it.
 */
export function ProjectRailRenameField({
  initial,
  placeholder,
  onCommit,
  onCancel,
}: ProjectRailRenameFieldProps) {
  const field = useRef<HTMLInputElement>(null);
  /** The name the field opened with, so the late re-select can tell "nothing typed yet". */
  const opened = useRef(initial);
  /** Enter, Esc and the blur that follows either all end the edit; only the first counts. */
  const finished = useRef(false);
  useEffect(() => {
    const input = field.current;
    input?.focus();
    input?.select();
    // The double-click that opened the field can still be settling and collapse the selection
    // to a caret, leaving the old name in front of what is typed. Select once more next frame,
    // only while nothing was typed.
    const frame = requestAnimationFrame(() => {
      if (input !== null && input.value === opened.current && document.activeElement === input) {
        input.select();
      }
    });
    return () => cancelAnimationFrame(frame);
  }, []);
  const finish = (commit: boolean): void => {
    if (finished.current) {
      return;
    }
    finished.current = true;
    const value = field.current?.value.trim() ?? "";
    if (commit && value !== initial) {
      onCommit(value === "" ? null : value);
    } else {
      onCancel();
    }
  };
  return (
    <Input
      ref={field}
      defaultValue={initial}
      placeholder={placeholder}
      maxLength={MAX_TAB_NAME_LENGTH}
      aria-label="Session name"
      spellcheck={false}
      className="h-6 text-sm"
      onKeyDown={(event: KeyboardEvent) => {
        event.stopPropagation();
        // 229 is the key code a browser reports for a key an input method handled.
        if (event.isComposing || event.keyCode === 229) {
          return;
        }
        if (event.key === "Enter") {
          finish(true);
        } else if (event.key === "Escape") {
          finish(false);
        }
      }}
      onBlur={() => finish(true)}
    />
  );
}
