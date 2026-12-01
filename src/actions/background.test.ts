import { describe, expect, it } from "vitest";
import type { SessionMeta } from "../lib/types";
import { isBackground, listed } from "./background";

const meta = (o: Partial<SessionMeta>) => ({ agent: "claude", background: true, remote: null, ...o }) as SessionMeta;

describe("background mode", () => {
  it("applies to local Claude panes that opted in", () => {
    expect(isBackground(meta({}))).toBe(true);
    expect(isBackground(meta({ background: false }))).toBe(false);
    expect(isBackground(meta({ agent: "codex" }))).toBe(false);
    expect(isBackground(meta({ remote: { hostId: "h", dir: "" } }))).toBe(false);
    expect(isBackground(undefined)).toBe(false);
  });

  it("finds only the pane's own listed session", () => {
    const list = [
      { id: "16398b36", sessionId: "16398b36-2172", status: "idle", cwd: null, live: true },
      { id: "aaaa1111", sessionId: null, status: null, cwd: null, live: false },
    ];
    expect(listed(list, "16398b36")?.sessionId).toBe("16398b36-2172");
    expect(listed(list, "aaaa1111")?.live).toBe(false);
    expect(listed(list, "deadbeef")).toBeNull();
    expect(listed(list, null)).toBeNull();
  });
});
