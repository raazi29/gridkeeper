import { describe, expect, it } from "vitest";
import type { SessionId } from "../lib/types";
import { NARROW_COLS, narrowAdvice, noteTerminalCols, useNarrowTerminals } from "./narrowPanes";

describe("narrow panes", () => {
  it("offers the grid when it gives wider panes, else maximize", () => {
    expect(narrowAdvice("columns", 5, false)).toBe("grid"); // 5 side by side -> 3 + 2
    expect(narrowAdvice("columns", 3, false)).toBe("grid"); // 3 -> 2 + 1
    expect(narrowAdvice("columns", 2, false)).toBe("maximize"); // grid of 2 is still 2 side by side
    expect(narrowAdvice("grid", 9, false)).toBe("maximize");
    expect(narrowAdvice("rows", 4, false)).toBe("maximize"); // full width already: only maximize helps
  });

  it("offers nothing for a single or maximized pane", () => {
    expect(narrowAdvice("columns", 1, false)).toBeNull();
    expect(narrowAdvice("columns", 5, true)).toBeNull();
  });

  it("tracks only narrow terminals, and only on change", () => {
    const id = "s1" as SessionId;
    let updates = 0;
    const off = useNarrowTerminals.subscribe(() => updates++);
    noteTerminalCols(id, 120);
    expect(updates).toBe(0);
    noteTerminalCols(id, 38);
    noteTerminalCols(id, 38);
    expect(useNarrowTerminals.getState().cols[id]).toBe(38);
    expect(updates).toBe(1);
    noteTerminalCols(id, NARROW_COLS);
    expect(id in useNarrowTerminals.getState().cols).toBe(false);
    noteTerminalCols(id, null);
    expect(updates).toBe(2);
    off();
  });
});
