import { describe, expect, it } from "vitest";
import type { RemoteHost } from "../../lib/types";
import { SETUP_SCRIPT, hostProblem, normalizeHost } from "./RemoteHosts";

const host = (p: Partial<RemoteHost> = {}): RemoteHost => ({
  id: "h1",
  name: " Oracle ",
  host: " 203.0.113.7 ",
  user: " ubuntu ",
  port: null,
  identityFile: "  ",
  defaultDir: "  ",
  ...p,
});

describe("remote hosts", () => {
  it("normalizes what was typed", () => {
    expect(normalizeHost(host())).toEqual({ id: "h1", name: "Oracle", host: "203.0.113.7", user: "ubuntu", port: null, identityFile: null, defaultDir: "~" });
    expect(normalizeHost(host({ port: 2222, identityFile: " C:\k " })).port).toBe(2222);
    expect(normalizeHost(host({ port: 2222, identityFile: " C:\k " })).identityFile).toBe("C:\k");
    for (const bad of [0, -1, 70000, 22.5, Number.NaN]) expect(normalizeHost(host({ port: bad })).port).toBeNull();
  });

  it("rejects hosts and users that ssh would read as options or split", () => {
    expect(hostProblem(host())).toBeNull();
    expect(hostProblem(host({ host: "" }))).toBe("host");
    expect(hostProblem(host({ host: "-oProxyCommand=calc" }))).toBe("host");
    expect(hostProblem(host({ host: "a b" }))).toBe("host");
    expect(hostProblem(host({ user: "-l" }))).toBe("user");
    expect(hostProblem(host({ user: "" }))).toBeNull(); // ssh's default user
  });

  it("setup script installs tmux and Claude Code and signs in", () => {
    expect(SETUP_SCRIPT).toContain("tmux");
    expect(SETUP_SCRIPT).toContain("https://claude.ai/install.sh");
    expect(SETUP_SCRIPT.split("\n").pop()).toMatch(/^claude\b/);
  });
});
