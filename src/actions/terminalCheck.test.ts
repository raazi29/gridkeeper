import { describe, expect, it } from "vitest";
import type { TerminalCheck } from "../terminal/registry";
import { terminalIssues } from "./terminalCheck";

const check = (over: Partial<TerminalCheck> = {}): TerminalCheck => ({
  cols: 100,
  rows: 30,
  ptyCols: 100,
  ptyRows: 30,
  fontFamily: "JetBrains Mono Variable",
  fontSize: 13,
  fontLoaded: true,
  cellWidth: 7.8,
  fontWidth: 7.8,
  renderer: "webgl",
  ...over,
});

describe("terminal check", () => {
  it("finds nothing in a healthy pane", () => {
    expect(terminalIssues(check(), true, "claude")).toEqual([]);
  });

  it("flags a process told a different size, only while it runs", () => {
    expect(terminalIssues(check({ ptyCols: 120 }), true, "claude")).toEqual(["size"]);
    expect(terminalIssues(check({ ptyRows: 20 }), true, "claude")).toEqual(["size"]);
    expect(terminalIssues(check({ ptyCols: 120 }), false, "claude")).toEqual([]);
    expect(terminalIssues(check({ ptyCols: 0, ptyRows: 0 }), true, "claude")).toEqual([]); // not sent yet
  });

  it("flags a font measured before it loaded", () => {
    expect(terminalIssues(check({ fontLoaded: false }), true, "shell" as never)).toEqual(["font"]);
    expect(terminalIssues(check({ cellWidth: 7.62, fontWidth: 7.8 }), true, "powershell")).toEqual(["cell"]);
    expect(terminalIssues(check({ cellWidth: null }), true, "powershell")).toEqual([]);
  });

  it("flags narrow agent panes, not narrow shells", () => {
    expect(terminalIssues(check({ cols: 38, ptyCols: 38 }), true, "claude")).toEqual(["narrow"]);
    expect(terminalIssues(check({ cols: 38, ptyCols: 38 }), true, "codex")).toEqual(["narrow"]);
    expect(terminalIssues(check({ cols: 38, ptyCols: 38 }), true, "powershell")).toEqual([]);
  });
});
