import { describe, expect, it } from "vitest";
import type { SessionId, SessionMeter } from "../lib/types";
import { COMPACT_TEXT, DEFAULT_PREFS, clearCommand, handoffNotePath, noteRequestText, resumeText, shouldSuggest, supportsContextSaver } from "./contextSaver";

const meter = (over: Partial<SessionMeter> = {}): SessionMeter => ({
  sessionId: "s1" as SessionId,
  status: "metered",
  note: null,
  chained: false,
  claudeSessionId: "conv-a",
  costUsd: null,
  paneCostUsd: null,
  contextPct: 50,
  contextSize: null,
  inputTokens: null,
  outputTokens: null,
  apiDurationMs: null,
  durationMs: null,
  model: null,
  fiveHourPct: null,
  sevenDayPct: null,
  updatedMs: 1,
  ...over,
});

describe("context saver", () => {
  it("supports Claude Code only (documented /clear and /compact <instructions>)", () => {
    expect(supportsContextSaver("claude")).toBe(true);
    expect(supportsContextSaver("codex")).toBe(false);
    expect(supportsContextSaver("powershell")).toBe(false);
    expect(supportsContextSaver("generic")).toBe(false);
    expect(supportsContextSaver(null)).toBe(false);
    expect(clearCommand("claude")).toBe("/clear");
  });

  it("puts the note in the project's .gridkeeper/handoff folder, named after the session", () => {
    expect(handoffNotePath("D:\\work\\app", "Builder 1")).toBe("D:\\work\\app\\.gridkeeper\\handoff\\builder-1.md");
    expect(handoffNotePath("/home/me/app/", "lead")).toBe("/home/me/app/.gridkeeper/handoff/lead.md");
    expect(handoffNotePath(null, "lead")).toBe(".gridkeeper/handoff/lead.md");
    expect(handoffNotePath("/p", "!!!")).toBe("/p/.gridkeeper/handoff/agent.md");
  });

  it("suggests once per conversation at or above the threshold", () => {
    const seen = new Set<string>();
    expect(shouldSuggest(meter({ contextPct: 69 }), DEFAULT_PREFS, seen)).toBeNull();
    const key = shouldSuggest(meter({ contextPct: 70 }), DEFAULT_PREFS, seen);
    expect(key).toBe("s1:conv-a");
    seen.add(key!);
    expect(shouldSuggest(meter({ contextPct: 90 }), DEFAULT_PREFS, seen)).toBeNull();
    // a /clear starts a new conversation id: eligible again
    expect(shouldSuggest(meter({ contextPct: 90, claudeSessionId: "conv-b" }), DEFAULT_PREFS, seen)).toBe("s1:conv-b");
  });

  it("never suggests from an earlier run's data (status not metered)", () => {
    expect(shouldSuggest(meter({ contextPct: 95, status: "unknown" }), DEFAULT_PREFS, new Set())).toBeNull();
    expect(shouldSuggest(meter({ contextPct: 95, status: "customSettings" }), DEFAULT_PREFS, new Set())).toBeNull();
  });

  it("never suggests when off or without data", () => {
    expect(shouldSuggest(meter({ contextPct: 99 }), { mode: "off", pct: 70 }, new Set())).toBeNull();
    expect(shouldSuggest(meter({ contextPct: null }), DEFAULT_PREFS, new Set())).toBeNull();
    expect(shouldSuggest(undefined, DEFAULT_PREFS, new Set())).toBeNull();
  });

  it("types single lines that name the note", () => {
    const p = "/p/.gridkeeper/handoff/lead.md";
    for (const line of [noteRequestText(p), resumeText(p), COMPACT_TEXT]) expect(line).not.toMatch(/[\r\n]/);
    expect(noteRequestText(p)).toContain(p);
    expect(resumeText(p)).toContain(p);
    expect(COMPACT_TEXT.startsWith("/compact ")).toBe(true);
  });
});
