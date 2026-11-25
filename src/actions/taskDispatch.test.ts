import { describe, expect, it } from "vitest";
import { missionPathOf, taskAgentName, taskBranch, taskStartPrompt } from "./taskDispatch";

describe("task dispatch", () => {
  it("names the agent after the task's first meaningful words", () => {
    expect(taskAgentName("Implement /auth/callback and token storage")).toBe("implement-authcallback");
    expect(taskAgentName("Wire the button to /auth/start")).toBe("wire-button-authstart");
    expect(taskAgentName("Fix `npm test` on Windows")).toBe("fix-npm-test");
    expect(taskAgentName("!!!")).toBe("task");
    expect(taskAgentName("supercalifragilisticexpialidocious words here").length).toBeLessThanOrEqual(34);
  });

  it("keeps names short enough for an @owner tag", () => {
    for (const s of ["Refactor the configuration loader into separate modules", "a b c d e f"]) {
      expect(taskAgentName(s).length).toBeLessThanOrEqual(24);
    }
  });

  it("uses a gk/ branch and the project's mission path", () => {
    expect(taskBranch("fix-login")).toBe("gk/fix-login");
    expect(missionPathOf("D:\\work\\app\\")).toBe("D:\\work\\app\\.gridkeeper\\mission.md");
    expect(missionPathOf("/home/me/app")).toBe("/home/me/app/.gridkeeper/mission.md");
  });

  it("builds a single-line prompt naming the task, the owner and the board protocol", () => {
    const p = taskStartPrompt("/p/.gridkeeper/mission.md", "fix-login", 'Fix "login"\nbutton', null);
    expect(p).not.toMatch(/[\r\n]/);
    expect(p).toContain("@fix-login");
    expect(p).toContain("\"Fix 'login' button\"");
    expect(p).toContain("'[~]'");
    expect(taskStartPrompt("/m", "a", "t", "Project memory: read X.")).toMatch(/Project memory: read X\.$/);
  });
});
