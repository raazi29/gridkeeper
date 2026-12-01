// Dev-server ports for parallel agents: every pane in a worktree gets its own PORT (3100-3899), so two
// agents building the same web app don't both start on 3000. Assigned once when the pane starts and kept
// in its meta; no polling. Next.js, Create React App, Express, Remix, Astro and most servers read PORT;
// Vite needs `--port $PORT` (the settings hint says so).

import type { EnvVar, SessionMeta } from "./types";

export const DEV_PORT_MIN = 3100;
export const DEV_PORT_MAX = 3899;

/** The lowest free port in the range, or null when all are taken (pure). */
export function pickDevPort(taken: Set<number>): number | null {
  for (let p = DEV_PORT_MIN; p <= DEV_PORT_MAX; p++) if (!taken.has(p)) return p;
  return null;
}

/** Whether a pane gets a dev port: local, in a worktree, and no PORT of its own (pure). */
export function wantsDevPort(m: SessionMeta, enabled: boolean): boolean {
  return enabled && !!m.worktree && !m.remote && !m.env.some((e) => e.key.toUpperCase() === "PORT");
}

/**
 * The pane's port: its kept one unless another pane holds it or something listens on it, else a new one
 * (pure). `others` = the other panes' metas, `listening` = ports open on this machine as Gridkeeper knows them.
 */
export function devPortFor(m: SessionMeta, others: SessionMeta[], listening: Set<number>): number | null {
  const taken = new Set<number>(listening);
  for (const o of others) if (o.id !== m.id && o.devPort) taken.add(o.devPort);
  if (m.devPort && !taken.has(m.devPort)) return m.devPort;
  return pickDevPort(taken);
}

export function withPort(env: EnvVar[], port: number): EnvVar[] {
  return [...env, { key: "PORT", value: String(port) }];
}
