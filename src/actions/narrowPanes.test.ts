import { describe, expect, it } from "vitest";
import type { SessionId } from "../lib/types";
import { NARROW_COLS, noteTerminalCols, shouldOfferMaximize, useNarrowTerminals } from "./narrowPanes";

describe("narrow panes", () => {
  it("offers maximize only in a multi-pane group that is not maximized", () => {
    expect(shouldOfferMaximize(5, false)).toBe(true);
    expect(shouldOfferMaximize(2, false)).toBe(true);
    expect(shouldOfferMaximize(1, false)).toBe(false); // one pane: only a wider window helps
    expect(shouldOfferMaximize(5, true)).toBe(false);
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
