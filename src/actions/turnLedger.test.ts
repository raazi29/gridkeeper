import { describe, expect, it } from "vitest";
import type { SessionMeta, TurnSnapshot } from "../lib/types";
import { findOverlaps, hasFindings, norm, sharedWith, submits, trackable, type Turn } from "./turnLedger";

const snap = (common: string, at = 1000): TurnSnapshot => ({ root: "D:\\w\\a", common, tree: "t", head: null, branch: "main", skipped: 0, at });
const turn = (paneId: string, files: string[], o: Partial<Turn> = {}): Turn => ({
  id: `${paneId}-t`,
  paneId,
  from: snap("C:/r/.git"),
  to: snap("C:/r/.git"),
  review: { files: files.map((path) => ({ status: "M", path })), depsAdded: [], secrets: [] },
  overlaps: [],
  ...o,
});

describe("turn ledger", () => {
  it("opens a turn on a submitted line, not on keys or pastes", () => {
    expect(submits("\r")).toBe(true);
    expect(submits("fix the bug\r")).toBe(true);
    expect(submits("a")).toBe(false);
    expect(submits("\u001b[200~line\rline\u001b[201~")).toBe(false);
  });

  it("tracks local agent panes only, when enabled", () => {
    const m = (o: Partial<SessionMeta>) => ({ agent: "claude", cwd: "D:\\a", remote: null, ...o }) as SessionMeta;
    expect(trackable(m({}), true)).toBe(true);
    expect(trackable(m({}), false)).toBe(false);
    expect(trackable(m({ agent: "powershell" }), true)).toBe(false);
    expect(trackable(m({ remote: { hostId: "h", dir: "" } }), true)).toBe(false);
  });

  it("finds files another pane's recent turn in the same repository changed", () => {
    const mine = turn("a", ["src/api.ts", "src/ui.tsx"]);
    const all = {
      b: [turn("b", ["src/api.ts", "README.md"], { to: { ...snap("C:/r/.git", 3 * 3600_000 - 60_000), root: "D:\\w\\b" } })],
      c: [turn("c", ["src/ui.tsx"], { to: snap("C:/other/.git") })],
      d: [turn("d", ["src/ui.tsx"], { undone: { before: snap("x"), after: snap("x") } })],
      e: [turn("e", ["src/ui.tsx"], { to: { ...snap("C:/r/.git", 0), root: "D:\\w\\e" } })],
    };
    const out = findOverlaps(mine, all, { b: "builder" }, 3 * 3600_000);
    expect(out).toEqual([{ paneId: "b", name: "builder", files: ["src/api.ts"] }]);
  });

  it("never calls panes in the same checkout an overlap; marks them as sharing the turn", () => {
    const mine = turn("a", ["src/api.ts"], { from: snap("C:/r/.git", 1000), to: snap("C:/r/.git", 5000) });
    const sameFolder = turn("b", ["src/api.ts"], { from: snap("C:/r/.git", 2000), to: snap("C:/r/.git", 4000) });
    const otherWorktree = turn("c", ["src/api.ts"], { to: { ...snap("C:/r/.git", 4000), root: "D:\\w\\c" } });
    const all = { b: [sameFolder], c: [otherWorktree] };
    const names = { b: "builder", c: "scout", d: "tester" };
    expect(findOverlaps(mine, all, names, 6000).map((o) => o.paneId)).toEqual(["c"]);
    expect(sharedWith(mine, all, [["d", "d:/w/a/"]], names)).toEqual(["builder", "tester"]);
    // A turn of the same folder that ended before this one began is not shared.
    const earlier = turn("b", ["x"], { from: snap("C:/r/.git", 100), to: snap("C:/r/.git", 900) });
    expect(sharedWith(mine, { b: [earlier] }, [], names)).toEqual([]);
  });

  it("toasts only on a finding", () => {
    expect(hasFindings(turn("a", ["x"]))).toBe(false);
    expect(hasFindings({ ...turn("a", ["x"]), overlaps: [{ paneId: "b", name: "b", files: ["x"] }] })).toBe(true);
    expect(hasFindings({ ...turn("a", ["x"]), review: { files: [], depsAdded: ["left-pad (package.json)"], secrets: [] } })).toBe(true);
  });

  it("compares paths the same way on every spelling", () => {
    expect(norm("D:\\Work\\App\\")).toBe("d:/work/app");
    expect(norm("d:/work/app")).toBe("d:/work/app");
  });
});
