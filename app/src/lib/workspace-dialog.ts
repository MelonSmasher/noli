// Modal dialogs live in the top layer, so their position must use viewport
// coordinates rather than the sidebar that mounts them.
export function workspaceDialog(dialog: HTMLDialogElement) {
  const workspace = document.querySelector<HTMLElement>(".workspace");
  if (!workspace) return;

  function position() {
    const rect = workspace!.getBoundingClientRect();
    dialog.style.setProperty("--dialog-x", `${rect.left + rect.width / 2}px`);
    dialog.style.setProperty("--dialog-y", `${rect.top + rect.height / 2}px`);
    dialog.style.setProperty("--dialog-width", `${Math.max(0, rect.width - 32)}px`);
    dialog.style.setProperty("--dialog-height", `${Math.max(0, rect.height - 32)}px`);
  }

  const observer = new ResizeObserver(position);
  observer.observe(workspace);
  // Sidebar visibility can move the workspace without changing its size.
  observer.observe(document.documentElement);
  window.addEventListener("resize", position);
  position();
  return {
    destroy() {
      observer.disconnect();
      window.removeEventListener("resize", position);
    },
  };
}

/** Closes a modal when a press both starts and ends on its backdrop, so a
 * drag that begins inside (selecting search text) never dismisses it. */
export function dismissOnOutsideClick(dialog: HTMLDialogElement, close: () => void) {
  let pressedOutside = false;
  // The backdrop belongs to the dialog element, so its events target the dialog itself.
  const outside = (event: MouseEvent) => {
    if (event.target !== dialog) return false;
    const rect = dialog.getBoundingClientRect();
    return event.clientX < rect.left || event.clientX > rect.right || event.clientY < rect.top || event.clientY > rect.bottom;
  };
  const down = (event: PointerEvent) => { pressedOutside = event.button === 0 && outside(event); };
  const click = (event: MouseEvent) => {
    const dismiss = pressedOutside && outside(event);
    pressedOutside = false;
    if (dismiss) close();
  };
  dialog.addEventListener("pointerdown", down);
  dialog.addEventListener("click", click);
  return {
    update(next: () => void) { close = next; },
    destroy() {
      dialog.removeEventListener("pointerdown", down);
      dialog.removeEventListener("click", click);
    },
  };
}
