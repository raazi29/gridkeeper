import { describe, expect, it } from "vitest";
import { keepsFocus } from "./paneFocus";

const el = (tagName: string, ...ancestors: string[]) => ({
  tagName,
  closest: (sel: string) => (sel.split(",").some((s) => ancestors.includes(s.trim())) ? {} : null),
});

describe("pane click focus", () => {
  it("moves focus away from another pane's terminal", () => {
    expect(keepsFocus(el("TEXTAREA", ".xterm"))).toBe(false);
  });

  it("moves focus away from a header button or the page", () => {
    expect(keepsFocus(el("BUTTON"))).toBe(false);
    expect(keepsFocus(el("BODY"))).toBe(false);
    expect(keepsFocus(null)).toBe(false);
  });

  it("keeps focus in text fields, menus and dialogs", () => {
    expect(keepsFocus(el("INPUT"))).toBe(true); // rename box, find bar
    expect(keepsFocus(el("TEXTAREA"))).toBe(true);
    expect(keepsFocus(el("BUTTON", ".menu-root"))).toBe(true);
    expect(keepsFocus(el("BUTTON", ".modal"))).toBe(true);
  });
});
