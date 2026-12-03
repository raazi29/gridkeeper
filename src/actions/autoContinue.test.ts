import { describe, expect, it } from "vitest";
import { allowRestart, continuable, isCrashExit, lastLines, parseLimitReset, reconnectDelay, workingIds } from "./autoContinue";

// Local time: Tuesday 2 December 2025, 13:20.
const NOW = new Date(2025, 11, 2, 13, 20, 0).getTime();
const at = (d: number, h: number, m = 0) => new Date(2025, 11, d, h, m, 0).getTime();

describe("usage limit resets", () => {
  it("reads Claude Code's reset times", () => {
    expect(parseLimitReset("5-hour limit reached ∙ resets 3pm", NOW)).toBe(at(2, 15));
    expect(parseLimitReset("Claude usage limit reached. Your limit will reset at 5:30 pm (Asia/Calcutta).", NOW)).toBe(at(2, 17, 30));
    expect(parseLimitReset("You've hit your limit · resets 11am (Europe/London)", NOW)).toBe(at(3, 11)); // tomorrow
    expect(parseLimitReset("Weekly limit reached ∙ resets Mon 10am", NOW)).toBe(at(8, 10));
    expect(parseLimitReset("Opus limit reached ∙ resets Dec 5 at 9am", NOW)).toBe(at(5, 9));
    expect(parseLimitReset("Claude AI usage limit reached|1764682800", NOW)).toBe(1764682800 * 1000);
    expect(parseLimitReset("resets 12am", NOW)).toBeNull(); // no limit message
  });

  it("reads Codex's relative and clock forms", () => {
    expect(parseLimitReset("You've hit your usage limit. Try again in 2 hours 13 minutes.", NOW)).toBe(NOW + (133 * 60_000));
    expect(parseLimitReset("You've hit your usage limit. Try again in 45 minutes.", NOW)).toBe(NOW + 45 * 60_000);
    expect(parseLimitReset("You've hit your usage limit. Try again at 3:05 PM.", NOW)).toBe(at(2, 15, 5));
  });

  it("only looks at the last lines of output", () => {
    const lines = ['+ "5-hour limit reached resets 3pm"', ...Array.from({ length: 20 }, (_, i) => `line ${i}`), "", "> "];
    expect(parseLimitReset(lastLines(lines.join("\n"), 12), NOW)).toBeNull();
    expect(lastLines(["a", "", " b ", "c", ""].join("\n"), 2)).toBe([" b", "c"].join("\n"));
  });

  it("only reads the last limit message and never a bare number", () => {
    const old = "limit reached ∙ resets 9am\n…lots of work…\nusage limit reached ∙ resets 4pm";
    expect(parseLimitReset(old, NOW)).toBe(at(2, 16));
    expect(parseLimitReset("usage limit: resets 3", NOW)).toBeNull();
    expect(parseLimitReset("all good, nothing to see", NOW)).toBeNull();
  });
});

describe("crash exits", () => {
  it("treats NTSTATUS errors and fatal signals as crashes, not quits or Ctrl+C", () => {
    expect(isCrashExit(0xc0000409)).toBe(true); // fail-fast (out of memory in practice)
    expect(isCrashExit(3221225477)).toBe(true); // 0xC0000005
    expect(isCrashExit(-1073741819)).toBe(true); // the same code as a signed int
    expect(isCrashExit(0xc000013a)).toBe(false); // Ctrl+C
    expect(isCrashExit(137)).toBe(true);
    for (const c of [0, 1, 2, 129, 130, 255, null]) expect(isCrashExit(c)).toBe(false);
  });

  it("limits restarts to 3 an hour and backs off reconnects", () => {
    const now = 10_000_000;
    expect(allowRestart([], now)).toBe(true);
    expect(allowRestart([now - 1000, now - 2000], now)).toBe(true);
    expect(allowRestart([now - 1000, now - 2000, now - 3000], now)).toBe(false);
    expect(allowRestart([now - 4_000_000, now - 1000, now - 2000], now)).toBe(true); // one is over an hour old
    expect([0, 1, 2, 3, 9].map(reconnectDelay)).toEqual([5_000, 20_000, 60_000, 120_000, 120_000]);
  });

  it("knows which agents can be told to continue and which panes are working", () => {
    expect(continuable("claude") && continuable("codex")).toBe(true);
    expect(continuable("powershell") || continuable("generic") || continuable(null)).toBe(false);
    expect(workingIds({ b: { state: "working" }, a: { state: "working" }, c: { state: "idle" } })).toEqual(["a", "b"]);
  });
});
