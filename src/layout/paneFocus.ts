// Which element keeps keyboard focus after a click in a pane (pure, unit-tested).

interface FocusLike {
  tagName: string;
  closest(selector: string): unknown;
}

/**
 * After a click in a pane's header or frame, should the focused element keep focus instead of the pane's
 * terminal? Yes for text fields (rename box, find bar), menus and dialogs. No for another terminal: xterm's
 * input is a textarea inside `.xterm`, and keeping it would leave keys going to the previous pane.
 */
export function keepsFocus(el: FocusLike | null | undefined): boolean {
  if (!el) return false;
  if (el.closest(".menu-root, [role=menu], .modal")) return true;
  if (el.closest(".xterm")) return false;
  return el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.tagName === "SELECT";
}
