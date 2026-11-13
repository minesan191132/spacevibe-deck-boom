import { useEffect, useRef } from "preact/hooks";
import { MAX_TAB_NAME_LENGTH } from "../../terminal/tabs-store";

/**
 * The in-place rename field every space surface shares (DL-35.3): Enter saves,
 * Esc cancels, an empty name commits `null` — back to the default label. Blur
 * saves, so pressing elsewhere never loses a typed name.
 *
 * An input method (Vietnamese Telex or VNI, Chinese, Japanese) owns Enter and Esc while it is
 * composing: they confirm or cancel the composed syllable, not the rename. Reading them as ours
 * ended the edit mid-word and kept the half-written text, so a key pressed during composition is
 * left to the input method.
 */
export interface SpaceRenameFieldProps {
  /** The current name; empty while the space is unnamed. */
  readonly initial: string;
  /** The default label, shown while the field is empty. */
  readonly placeholder: string;
  readonly onCommit: (name: string | null) => void;
  readonly onCancel: () => void;
  readonly class?: string;
}

export function SpaceRenameField(props: SpaceRenameFieldProps) {
  const field = useRef<HTMLInputElement>(null);
  /** The name the field opened with, so the late re-select can tell "nothing typed yet". */
  const opened = useRef(props.initial);
  /** Enter, Esc and the blur that follows them all end the edit; only the first counts. */
  const finished = useRef(false);
  useEffect(() => {
    const input = field.current;
    input?.focus();
    input?.select();
    // The double-click that opened this field can still be settling (its last mouse events land
    // after the mount and collapse the selection to a caret), which leaves the old name in front
    // of what is typed. Select once more on the next frame, only while nothing was typed.
    const frame = requestAnimationFrame(() => {
      if (input !== null && input.value === opened.current && document.activeElement === input) {
        input.select();
      }
    });
    return () => cancelAnimationFrame(frame);
  }, []);
  const finish = (commit: boolean): void => {
    if (finished.current) return;
    finished.current = true;
    const value = field.current?.value.trim() ?? "";
    if (commit && value !== props.initial) props.onCommit(value === "" ? null : value);
    else props.onCancel();
  };
  return (
    <input
      ref={field}
      class={`text-input text-input--small space-rename ${props.class ?? ""}`}
      type="text"
      defaultValue={props.initial}
      placeholder={props.placeholder}
      maxLength={MAX_TAB_NAME_LENGTH}
      aria-label="Space name"
      spellcheck={false}
      // The field owns its keys and presses: a chord or a mark's own handler
      // behind it must not see them (Space would otherwise press the mark).
      onClick={(event) => event.stopPropagation()}
      onDblClick={(event) => event.stopPropagation()}
      onPointerDown={(event) => event.stopPropagation()}
      onKeyDown={(event) => {
        event.stopPropagation();
        // 229 is the key code a browser reports for a key an input method handled.
        if (event.isComposing || event.keyCode === 229) return;
        if (event.key === "Enter") finish(true);
        else if (event.key === "Escape") finish(false);
      }}
      onBlur={() => finish(true)}
    />
  );
}
