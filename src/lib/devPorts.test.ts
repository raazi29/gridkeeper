import { describe, expect, it } from "vitest";
import type { SessionMeta } from "./types";
import { DEV_PORT_MIN, devPortFor, pickDevPort, wantsDevPort } from "./devPorts";

const meta = (o: Partial<SessionMeta>) =>
  ({ id: "a", env: [], worktree: { path: "D:\\w\\a", branch: "a" }, remote: null, devPort: null, ...o }) as unknown as SessionMeta;

describe("dev ports", () => {
  it("picks the lowest free port", () => {
    expect(pickDevPort(new Set())).toBe(DEV_PORT_MIN);
    expect(pickDevPort(new Set([3100, 3101]))).toBe(3102);
  });

  it("applies to local worktree panes without their own PORT", () => {
    expect(wantsDevPort(meta({}), true)).toBe(true);
    expect(wantsDevPort(meta({}), false)).toBe(false);
    expect(wantsDevPort(meta({ worktree: null }), true)).toBe(false);
    expect(wantsDevPort(meta({ remote: { hostId: "h", dir: "" } }), true)).toBe(false);
    expect(wantsDevPort(meta({ env: [{ key: "port", value: "5000" }] }), true)).toBe(false);
  });

  it("keeps a pane's port unless another pane or a server holds it", () => {
    const b = meta({ id: "b", devPort: 3100 });
    expect(devPortFor(meta({ devPort: 3105 }), [b], new Set())).toBe(3105);
    expect(devPortFor(meta({ devPort: 3100 }), [b], new Set())).toBe(3101);
    expect(devPortFor(meta({ devPort: 3105 }), [b], new Set([3105]))).toBe(3101);
    expect(devPortFor(meta({}), [b], new Set([3101]))).toBe(3102);
  });
});
