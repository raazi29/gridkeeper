import { describe, expect, it } from "vitest";
import type { SessionId } from "../lib/types";
import { computeOverlaps, overlapLines, type CheckoutFiles } from "./overlaps";

const co = (name: string, files: string[]): CheckoutFiles => ({ ids: [name as SessionId], names: [name], files });

describe("overlapping edits", () => {
  it("lists pairs that share files, most shared first", () => {
    const res = computeOverlaps([
      co("a", ["src/x.ts", "src/y.ts", "README.md"]),
      co("b", ["src/y.ts"]),
      co("c", ["src/x.ts", "src/y.ts"]),
      co("d", ["docs/z.md"]),
    ]);
    expect(res.map((o) => `${o.a.names[0]}-${o.b.names[0]}:${o.files.join(",")}`)).toEqual(["a-c:src/x.ts,src/y.ts", "a-b:src/y.ts", "b-c:src/y.ts"]);
  });

  it("matches paths case- and slash-insensitively", () => {
    expect(computeOverlaps([co("a", ["Src\\App.ts"]), co("b", ["src/app.ts"])])).toHaveLength(1);
  });

  it("finds nothing for disjoint or single checkouts", () => {
    expect(computeOverlaps([co("a", ["x"]), co("b", ["y"])])).toEqual([]);
    expect(computeOverlaps([co("a", ["x"])])).toEqual([]);
  });

  it("formats one line per pair and caps the file list", () => {
    const [line] = overlapLines(computeOverlaps([co("a", ["1", "2", "3", "4", "5", "6"]), co("b", ["1", "2", "3", "4", "5", "6"])]), 4);
    expect(line).toBe("a ↔ b: 1, 2, 3, 4 (+2)");
  });
});
