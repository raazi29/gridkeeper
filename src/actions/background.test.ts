import { describe, expect, it } from "vitest";
import type { SessionMeta } from "../lib/types";
import { attachable, isBackground } from "./background";

const meta = (o: Partial<SessionMeta>) => ({ agent: "claude", background: true, remote: null, ...o }) as SessionMeta;

describe("background mode", () => {
  it("applies to local Claude panes that opted in", () => {
    expect(isBackground(meta({}))).toBe(true);
    expect(isBackground(meta({ background: false }))).toBe(false);
    expect(isBackground(meta({ agent: "codex" }))).toBe(false);
    expect(isBackground(meta({ remote: { hostId: "h", dir: "" } }))).toBe(false);
    expect(isBackground(undefined)).toBe(false);
  });

  it("attaches only to the pane's own listed session", () => {
    const list = [
      { id: "16398b36", sessionId: "16398b36-2172", status: "idle", cwd: null },
      { id: "aaaa1111", sessionId: null, status: "busy", cwd: null },
    ];
    expect(attachable(list, "16398b36")?.sessionId).toBe("16398b36-2172");
    expect(attachable(list, "deadbeef")).toBeNull();
    expect(attachable(list, null)).toBeNull();
  });
});
