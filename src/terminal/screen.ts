// The bottom of a pane's screen, for checks that must not load the terminal registry (and xterm) themselves:
// registry.ts registers the reader. Used before Gridkeeper types a line into an agent.

import type { SessionId } from "../lib/types";

let reader: (id: SessionId, rows: number) => string[] | null = () => null;

export function setScreenReader(f: (id: SessionId, rows: number) => string[] | null): void {
  reader = f;
}

/** The last `rows` non-blank lines of the pane's live screen, or null when the pane has no terminal here. */
export const screenTail = (id: SessionId, rows = 14): string[] | null => reader(id, rows);

// Selection menus of agent CLIs: Claude Code ("Enter to confirm · Esc to cancel", "❯ 1. Yes"),
// Codex ("Press enter to confirm or esc to cancel", "› 1. Yes, proceed"). Enter there picks an option.
const MENU_HINT = /\b(enter to confirm|esc to cancel|enter to select)\b/i;
const NUMBERED_CHOICE = /^\s*[❯›>]\s*\d+\.\s/;

/** True when the screen bottom shows a menu, not a prompt for a new request (pure). */
export function menuOnScreen(lines: string[]): boolean {
  return lines.some((l) => MENU_HINT.test(l) || NUMBERED_CHOICE.test(l));
}
