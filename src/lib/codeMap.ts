// Code map hint for starter prompts. When the project already has a code knowledge graph (graphify's
// `graphify-out/GRAPH_REPORT.md` + `graph.json`), new agents are told to orient with it before grepping
// and opening files, which is where most exploration tokens go. Gridkeeper never builds or reads the map:
// it only checks that the report exists (one path_info call when a starter prompt is sent; no polling).

import { ipc } from "./ipc";

export interface CodeMap {
  report: string;
  graph: string;
}

function join(dir: string, ...parts: string[]): string {
  const sep = dir.includes("\\") && !dir.includes("/") ? "\\" : "/";
  return [dir.replace(/[\\/]+$/, ""), ...parts].join(sep);
}

/** Paths a graphify map would have in `projectDir`. Pure. */
export function graphifyPaths(projectDir: string): CodeMap {
  return { report: join(projectDir, "graphify-out", "GRAPH_REPORT.md"), graph: join(projectDir, "graphify-out", "graph.json") };
}

/** The sentence added to a starter prompt. Pure. */
export function codeMapLine(m: CodeMap): string {
  return (
    `Code map: before searching the code, read ${m.report} (architecture overview) to find the files you need ` +
    `instead of grepping or opening many files. ${m.graph} is large: search it for a symbol name, never open it whole. ` +
    "The map may be a little behind your branch."
  );
}

/** The code map line for `projectDir`, or null when there is no map (or the check fails). */
export async function codeMapHint(projectDir: string | null | undefined): Promise<string | null> {
  if (!projectDir) return null;
  const m = graphifyPaths(projectDir);
  try {
    const info = await ipc.pathInfo(m.report);
    return info.exists && !info.isDir ? codeMapLine(m) : null;
  } catch {
    return null;
  }
}
