import { describe, expect, it } from "vitest";
import { menuOnScreen } from "./screen";

describe("menuOnScreen", () => {
  it("sees Claude Code's folder trust and permission menus", () => {
    expect(menuOnScreen([" Claude Code'll be able to read, edit, and execute files here.", " ❯ No, exit", "   Yes, I trust this folder", " Enter to confirm · Esc to cancel"])).toBe(true);
    expect(menuOnScreen([" Do you want to make this edit to app.js?", " ❯ 1. Yes", "   2. Yes, allow all edits during this session", "   3. No"])).toBe(true);
  });

  it("sees Codex's approval menu", () => {
    expect(menuOnScreen(["  › 1. Yes, proceed (y)", "    2. No, and tell Codex what to do differently (esc)", "  Press enter to confirm or esc to cancel"])).toBe(true);
  });

  it("leaves a prompt waiting for a new request alone, even with a draft in it", () => {
    expect(menuOnScreen(["────────", "❯ Edit app.js so the greeting is hello", "────────", "  ⏵⏵ accept edits on (shift+tab to cycle)"])).toBe(false);
    expect(menuOnScreen(["› Ask Codex to do anything", "  ? for shortcuts"])).toBe(false);
    expect(menuOnScreen([])).toBe(false);
  });
});
