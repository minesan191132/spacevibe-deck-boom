// The renderer's only door to the Rust host: `window.__deckHost`, with the
// contract of `electron/preload.ts`. Injected as an initialization script, so
// it exists before the app's own scripts run.
//
// `__DECK_INVOKABLE__` and `__DECK_EVENTS__` are replaced at startup with the
// lists in `channels.rs`, so the closed sets have one source of truth.
(function () {
  "use strict";
  if (window.__deckHost !== undefined) {
    return;
  }

  const INVOKABLE = new Set(__DECK_INVOKABLE__);
  const LISTENABLE = new Set(__DECK_EVENTS__);

  function tauriInvoke(command, args) {
    // Tauri's own IPC primitive, read at call time: it is installed by
    // Tauri's initialization scripts, and this file must not depend on order.
    return window.__TAURI_INTERNALS__.invoke(command, args);
  }

  function asError(reason) {
    if (reason instanceof Error) {
      return reason;
    }
    if (typeof reason === "string") {
      return new Error(reason);
    }
    if (reason !== null && typeof reason === "object" && typeof reason.message === "string") {
      return new Error(reason.message);
    }
    return new Error(String(reason));
  }

  // WebView2 promises no order between two `invoke`s, and terminal input is
  // nothing but order: every call is numbered and the host releases them in
  // that order. The epoch names this document, so a reload starts at zero.
  const EPOCH = `${Math.round(performance.timeOrigin)}-${Math.random().toString(36).slice(2)}`;
  let sequence = 0;

  // Flow control for terminal output: the host stops sending a pane's output,
  // and then stops reading its PTY, until this page says it has taken it. One
  // acknowledgement per pane travels at a time; bytes taken meanwhile ride the
  // next one.
  const unacknowledged = new Map();
  // An acknowledgement nobody answers must not hold back the ones behind it.
  const ACKNOWLEDGE_TIMEOUT_MS = 2000;

  function acknowledge(id, bytes) {
    const waiting = unacknowledged.get(id);
    if (waiting !== undefined) {
      waiting.bytes += bytes;
      waiting.due = true;
      return;
    }
    const state = { bytes: 0, due: false };
    unacknowledged.set(id, state);
    const send = (count) => {
      let settled = false;
      // Once per call: an answer after the timeout must not start a second chain.
      const settle = () => {
        if (settled) {
          return;
        }
        settled = true;
        clearTimeout(timer);
        if (!state.due) {
          unacknowledged.delete(id);
          return;
        }
        const next = state.bytes;
        state.bytes = 0;
        state.due = false;
        send(next);
      };
      const timer = setTimeout(settle, ACKNOWLEDGE_TIMEOUT_MS);
      tauriInvoke("deck_pty_ack", { id, bytes: count })
        .catch((error) => console.warn("Deck: could not acknowledge terminal output", error))
        .finally(settle);
    };
    send(bytes);
  }

  // A lone surrogate is a legal JavaScript string that the host cannot read:
  // the whole call would fail to arrive and leave a gap in the call order. It
  // becomes U+FFFD, as `node-pty` writes it.
  function readable(channel, payload) {
    if (channel !== "write_pty" || typeof payload?.data !== "string") {
      return payload;
    }
    return { ...payload, data: payload.data.toWellFormed() };
  }

  // Runs `task` after everything the current promise chain still has to do. A
  // message channel, not a timer: a hidden window throttles timers.
  function afterCurrentTask(task) {
    const channel = new MessageChannel();
    channel.port1.onmessage = () => {
      channel.port1.close();
      task();
    };
    channel.port2.postMessage(null);
  }

  // event name -> Set of handlers. One local table instead of one Tauri
  // listener per subscription: subscribing and unsubscribing are synchronous,
  // so an unlisten that runs before anything resolved still unlistens.
  const handlers = new Map();

  function deliver(event, payload) {
    const set = handlers.get(event);
    if (set === undefined) {
      return;
    }
    // A copy, so a handler that unlistens during delivery does not skip the
    // next one.
    for (const handler of Array.from(set)) {
      try {
        handler(payload);
      } catch (error) {
        console.error(`Deck: a "${event}" handler threw`, error);
      }
    }
  }

  function receive(event, payload, bytes) {
    deliver(event, payload);
    if (typeof bytes === "number") {
      acknowledge(payload.id, bytes);
    }
  }

  // The host calls this through `eval` on exactly one window (`emit_script`
  // in dispatch.rs). Non-writable so the page cannot swap the receiver.
  Object.defineProperty(window, "__deckHostEmit", {
    value: receive,
    writable: false,
    configurable: false,
    enumerable: false,
  });

  const host = Object.freeze({
    invoke(channel, payload) {
      if (!INVOKABLE.has(channel)) {
        return Promise.reject(new Error(`Deck: refused an unknown host channel "${channel}"`));
      }
      const call = {
        channel,
        payload: readable(channel, payload ?? {}),
        epoch: EPOCH,
        seq: sequence++,
      };
      return tauriInvoke("deck_invoke", call).then(
        (reply) => {
          // `{}` is the host's `undefined`, `{ v }` any value including null.
          const value =
            reply !== null && typeof reply === "object" && "v" in reply ? reply.v : undefined;
          if (channel === "spawn_shell") {
            // The host holds the new pane's output until the renderer, which
            // gets the id from this promise, has had its turn to place it.
            afterCurrentTask(() => acknowledge(value, 0));
          }
          return value;
        },
        (reason) => {
          throw asError(reason);
        },
      );
    },
    listen(event, handler) {
      if (!LISTENABLE.has(event)) {
        console.warn(`Deck: refused an unknown host event "${event}"`);
        return () => {};
      }
      let set = handlers.get(event);
      if (set === undefined) {
        set = new Set();
        handlers.set(event, set);
      }
      // A wrapper per call, so subscribing one function twice yields two
      // independent subscriptions, as `ipcRenderer.on` does.
      const subscription = (payload) => handler(payload);
      set.add(subscription);
      return () => {
        set.delete(subscription);
      };
    },
    // WebView2 gives a DOM drop no filesystem path; native drops arrive with
    // the file slice (A4). Until then a drop resolves to nothing, as a File
    // built in JavaScript does under Electron.
    getPathForFile() {
      return "";
    },
    async grantDroppedWorkspace() {
      return null;
    },
  });

  Object.defineProperty(window, "__deckHost", {
    value: host,
    writable: false,
    configurable: false,
    enumerable: false,
  });

  // ── Caption buttons ────────────────────────────────────────────────────
  // Under Electron on Windows the OS paints minimise / maximise / close inside
  // Deck's 34px frame row (Window Controls Overlay), and the renderer reserves
  // their 138px footprint (`22-caption-overlay.css`). This window has no
  // native frame, so the same three buttons are drawn here, in that footprint,
  // in the colours the renderer publishes through `window_set_title_bar_overlay`.
  if (!navigator.userAgent.includes("Windows")) {
    return;
  }

  const GLYPH = {
    minimize: "",
    maximize: "",
    restore: "",
    close: "",
  };

  let root = null;
  let maximizeButton = null;
  let colors = { color: "#0a0a0a", symbolColor: "#cbcbcb" };
  let maximized = false;

  function paint() {
    if (root === null) {
      return;
    }
    root.host.style.setProperty("--deck-caption-bg", colors.color);
    root.host.style.setProperty("--deck-caption-ink", colors.symbolColor);
    maximizeButton.textContent = maximized ? GLYPH.restore : GLYPH.maximize;
    maximizeButton.setAttribute("aria-label", maximized ? "Restore" : "Maximize");
  }

  Object.defineProperty(window, "__deckHostCaption", {
    value: Object.freeze({
      colors(color, symbolColor) {
        colors = { color, symbolColor };
        paint();
      },
      maximized(value) {
        maximized = value === true;
        paint();
      },
    }),
    writable: false,
    configurable: false,
    enumerable: false,
  });

  const STYLE = `
    :host {
      all: initial;
      position: fixed;
      top: 0;
      right: 0;
      z-index: 2147483647;
      display: flex;
      height: calc(34px / var(--gui-zoom, 1));
      background: var(--deck-caption-bg);
      -webkit-app-region: no-drag;
      user-select: none;
    }
    button {
      all: unset;
      box-sizing: border-box;
      width: calc(46px / var(--gui-zoom, 1));
      height: 100%;
      display: flex;
      align-items: center;
      justify-content: center;
      font-family: "Segoe Fluent Icons", "Segoe MDL2 Assets";
      font-size: calc(10px / var(--gui-zoom, 1));
      color: var(--deck-caption-ink);
      background: transparent;
      -webkit-app-region: no-drag;
      cursor: default;
    }
    button:hover {
      background: color-mix(in srgb, var(--deck-caption-ink) 12%, transparent);
    }
    button:active {
      background: color-mix(in srgb, var(--deck-caption-ink) 22%, transparent);
    }
    /* The Windows close-button reds Chromium's overlay uses. */
    button.close:hover {
      background: #e81123;
      color: #ffffff;
    }
    button.close:active {
      background: #f1707a;
      color: #ffffff;
    }
    :host(.inactive) button:not(:hover) {
      opacity: 0.45;
    }
  `;

  function button(action, label, glyph, extraClass) {
    const element = document.createElement("button");
    element.type = "button";
    element.tabIndex = -1;
    element.setAttribute("aria-label", label);
    element.textContent = glyph;
    if (extraClass) {
      element.className = extraClass;
    }
    element.addEventListener("click", () => {
      tauriInvoke("deck_caption", { action }).catch((error) => {
        console.warn("Deck: caption button failed", error);
      });
    });
    // The buttons are not part of the page: keep their presses away from the
    // renderer's own pointer handling.
    element.addEventListener("mousedown", (event) => event.stopPropagation());
    element.addEventListener("dblclick", (event) => event.stopPropagation());
    return element;
  }

  function mount() {
    const hostElement = document.createElement("deck-caption-buttons");
    hostElement.setAttribute("role", "group");
    hostElement.setAttribute("aria-label", "Window controls");
    // Closed: the app's stylesheets and queries cannot reach inside.
    root = hostElement.attachShadow({ mode: "closed" });
    const style = document.createElement("style");
    style.textContent = STYLE;
    root.appendChild(style);
    root.appendChild(button("minimize", "Minimize", GLYPH.minimize));
    maximizeButton = button("toggle_maximize", "Maximize", GLYPH.maximize);
    root.appendChild(maximizeButton);
    root.appendChild(button("close", "Close", GLYPH.close, "close"));
    // Last in the body: a no-drag region painted after the app's drag
    // surfaces is what carves the buttons out of them.
    document.body.appendChild(hostElement);
    window.addEventListener("blur", () => hostElement.classList.add("inactive"));
    window.addEventListener("focus", () => hostElement.classList.remove("inactive"));
    paint();
  }

  if (document.body !== null) {
    mount();
  } else {
    document.addEventListener("DOMContentLoaded", mount, { once: true });
  }
})();
