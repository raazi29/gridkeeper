import { describe, expect, it } from "vitest";
import type { SessionMeta } from "../lib/types";
import { agentFor, errorsMessage, portOf } from "./pageErrors";

const m = (id: string, agent: string) => ({ id, agent }) as unknown as SessionMeta;

describe("page errors", () => {
  it("reads the page's port", () => {
    expect(portOf("http://localhost:3101/x")).toBe(3101);
    expect(portOf("https://example.com")).toBe(443);
    expect(portOf("file:///C:/a.html")).toBeNull();
    expect(portOf(null)).toBeNull();
  });

  it("sends to the agent serving the page, else the group's first running agent", () => {
    const sessions = [m("page", "claude"), m("a", "claude"), m("b", "codex"), m("sh", "powershell")];
    const live = (id: string) => id !== "dead";
    const ports = { b: [{ port: 3101 }], sh: [{ port: 5173 }] };
    expect(agentFor("page", "http://localhost:3101/", sessions, live, ports, ["page", "a", "b"])).toBe("b");
    expect(agentFor("page", "http://localhost:5173/", sessions, live, ports, ["page", "sh", "a"])).toBe("a");
    expect(agentFor("page", null, sessions, () => false, ports, ["a"])).toBeNull();
  });

  it("types one line: each error keeps its first lines", () => {
    const msg = errorsMessage("http://localhost:3101/", ["TypeError: x\n    at A\n    at B\n    at C", "boom"]);
    expect(msg).not.toMatch(/\n/);
    expect(msg).toContain("(1) TypeError: x / at A / at B  (2) boom");
  });

  it("strips every control character from page text", () => {
    const msg = errorsMessage("http://x/\u001b[A", ["a\rrm -rf /\u0003\u001b[Ab"]);
    // eslint-disable-next-line no-control-regex
    expect(msg).not.toMatch(/[\u0000-\u001f\u007f]/);
    expect(msg).toContain("a rm -rf /");
  });
});
