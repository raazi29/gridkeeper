import { describe, expect, it } from "vitest";
import { codeMapLine, graphifyPaths } from "./codeMap";

describe("code map hint", () => {
  it("points at graphify's report and graph in the project folder", () => {
    expect(graphifyPaths("D:\\work\\app")).toEqual({ report: "D:\\work\\app\\graphify-out\\GRAPH_REPORT.md", graph: "D:\\work\\app\\graphify-out\\graph.json" });
    expect(graphifyPaths("/home/me/app/").report).toBe("/home/me/app/graphify-out/GRAPH_REPORT.md");
  });

  it("is one line that names both files", () => {
    const line = codeMapLine(graphifyPaths("/p"));
    expect(line).not.toMatch(/[\r\n]/);
    expect(line).toContain("/p/graphify-out/GRAPH_REPORT.md");
    expect(line).toContain("/p/graphify-out/graph.json");
  });
});
