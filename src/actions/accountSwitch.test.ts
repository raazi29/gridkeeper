import { describe, expect, it } from "vitest";
import type { ClaudeProfile } from "../lib/types";
import { otherAccounts } from "./accountSwitch";

const acct = (id: string, loggedIn: boolean | null): ClaudeProfile =>
  ({ id, name: id, configDir: id === "default" ? null : `C:\\c\\${id}`, color: "#7B61FF", status: { loggedIn, likelyAuthenticated: false } }) as unknown as ClaudeProfile;

describe("account switch", () => {
  it("offers every other account, signed-in ones first", () => {
    const list = [acct("default", false), acct("a1", false), acct("a2", true)];
    expect(otherAccounts(list, null).map((p) => p.id)).toEqual(["a2", "a1"]); // null = Default
    expect(otherAccounts(list, "a2").map((p) => p.id)).toEqual(["default", "a1"]);
    expect(otherAccounts([acct("default", true)], null)).toEqual([]);
  });
});
