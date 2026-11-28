/**
 * Escape belongs to the most recently opened overlay layer.
 *
 * For popovers that must answer Escape wherever focus is: a fixed popover
 * opened by a click that left focus in the composer, for instance. While a
 * layer is open, window-level Escape handlers (dictation cancel, closing a
 * page) yield to it through `escapeLayerOpen()` or `defaultPrevented`. This
 * holds whichever window listener was registered first.
 *
 * An open dialog outranks every layer. The app opens dialogs only with
 * `showModal()`, so a dialog opened over a layer (⌘T's palette over the
 * radio picker) makes the layer inert. Escape is then the dialog's native
 * cancel, and the layer stays as it was. Other app handlers already yield
 * to `dialog[open]` the same way.
 */
const layers: { close: () => void }[] = [];

function owner(): { close: () => void } | undefined {
  return document.querySelector("dialog[open]") ? undefined : layers.at(-1);
}

function dismiss(event: KeyboardEvent): void {
  if (event.key !== "Escape" || event.defaultPrevented || event.isComposing) return;
  const top = owner();
  if (!top) return;
  event.preventDefault();
  event.stopImmediatePropagation();
  top.close();
}

/** Opens a layer whose `close` runs on the next Escape; the returned function removes it. */
export function openEscapeLayer(close: () => void): () => void {
  const layer = { close };
  layers.push(layer);
  if (layers.length === 1) window.addEventListener("keydown", dismiss, true);
  return () => {
    const index = layers.indexOf(layer);
    if (index < 0) return;
    layers.splice(index, 1);
    if (!layers.length) window.removeEventListener("keydown", dismiss, true);
  };
}

/** A layer owns the next Escape: one is open and no dialog is above it. */
export function escapeLayerOpen(): boolean {
  return !!owner();
}
