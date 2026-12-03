import { describe, expect, it } from "vitest";
import { nameParts } from "./paneName";

describe("pane name parts", () => {
  it("keeps a trailing number or short word visible", () => {
    expect(nameParts("Claude Code 8")).toEqual(["Claude Code", " 8"]);
    expect(nameParts("Builder #12")).toEqual(["Builder", " #12"]);
    expect(nameParts("api v2")).toEqual(["api", " v2"]);
    expect(nameParts("lane B")).toEqual(["lane", " B"]);
  });

  it("leaves other names whole", () => {
    expect(nameParts("lead")).toEqual(["lead"]);
    expect(nameParts("builder-1")).toEqual(["builder-1"]);
    expect(nameParts("Fix the auth bug")).toEqual(["Fix the auth bug"]);
    expect(nameParts("deploy 2026-11-25T10")).toEqual(["deploy 2026-11-25T10"]);
  });
});
