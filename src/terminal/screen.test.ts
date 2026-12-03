import { describe, expect, it } from "vitest";
import { looksLikeQuestion } from "../actions/starterPrompt";
import { menuOnScreen } from "./screen";

// Screens captured from Claude Code 2.1.335 in a Gridkeeper sandbox run.
const IDLE_AFTER_REPLY = [
  "● I re-read both files; the redo put my earlier edits back, and I changed nothing further.",
  "  Current state on disk:",
  "  - app.js — the greeting is \"hello again\", with your comment // my own edit after the turn still on line 3.",
  "  - package.json — dependencies lists both \"left-pad\": \"^1.3.0\" and \"is-odd\": \"^3.0.1\".",
  "  No commands were run, so neither package is installed and there is no lockfile entry.",
  "✻ Cooked for 5s · done 12:13 PM",
  "────────",
  "❯ commit this",
  "────────",
  "  ⏵⏵ accept edits on (shift+tab to cycle)",
];
const TRUST = [
  " Quick safety check: Is this a project you created or one you trust? (Like your own code,",
  " Claude Code'll be able to read, edit, and execute files here.",
  " ❯ No, exit",
  "   Yes, I trust this folder",
  " Enter to confirm · Esc to cancel",
];

describe("ready to type, on real screens", () => {
  it("an idle Claude after a reply is neither a menu nor a question", () => {
    expect(menuOnScreen(IDLE_AFTER_REPLY)).toBe(false);
    expect(looksLikeQuestion(IDLE_AFTER_REPLY.join("\n"))).toBe(false);
  });
  it("the folder trust screen is both", () => {
    expect(menuOnScreen(TRUST)).toBe(true);
    expect(looksLikeQuestion(TRUST.join("\n"))).toBe(true);
  });
});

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
