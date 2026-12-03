// "Send page errors to the agent" (browser panes): the preview's uncaught exceptions and console errors
// (kept by src-tauri/src/page_errors.rs, Windows native views) are typed into the agent that serves the page:
// the pane listening on the page's port, else the first running agent in the same group. On demand only.

import { t } from "../i18n";
import { ipc } from "../lib/ipc";
import type { AgentKind, SessionId, SessionMeta } from "../lib/types";
import { getNav } from "../browser/nav";
import { findGroupOf, isLive, useApp } from "../store/appStore";
import { usePorts } from "../store/ports";
import { confirmDialog } from "../store/uiStore";
import { notify } from "./notify";
import { readyForInput, readyToType } from "./turnLedger";

const AGENTS: AgentKind[] = ["claude", "codex", "generic"];

/** The port a page URL is served on, or null (pure). */
export function portOf(url: string | null | undefined): number | null {
  if (!url) return null;
  try {
    const u = new URL(url);
    if (u.protocol !== "http:" && u.protocol !== "https:") return null;
    return Number(u.port || (u.protocol === "https:" ? 443 : 80));
  } catch {
    return null;
  }
}

/** Page text is untrusted: every control character (CR, ESC, Ctrl+C...) becomes a space, so nothing in it acts as a key. */
// eslint-disable-next-line no-control-regex
const CONTROL = /[\u0000-\u001f\u007f-\u009f]/g;

/** One line to type into an agent's prompt (pure): each error keeps its first lines, joined; no control characters. */
export function errorsMessage(url: string | null, errors: string[]): string {
  const items = errors.map((e, i) => `(${i + 1}) ${e.split("\n").slice(0, 3).map((l) => l.replace(CONTROL, " ").trim()).filter(Boolean).join(" / ")}`);
  return (t("pageErrors.message", { url: (url ?? "").replace(CONTROL, ""), count: errors.length }) + " " + items.join("  ")).replace(CONTROL, " ");
}

/** The agent pane to send to (pure over the given state). */
export function agentFor(
  paneId: SessionId,
  url: string | null,
  sessions: SessionMeta[],
  live: (id: SessionId) => boolean,
  ports: Record<SessionId, { port: number }[]>,
  groupIds: SessionId[],
): SessionId | null {
  const isAgent = (id: SessionId) => id !== paneId && live(id) && AGENTS.includes(sessions.find((m) => m.id === id)?.agent as AgentKind);
  const port = portOf(url);
  if (port != null) {
    const server = Object.entries(ports).find(([sid, ps]) => isAgent(sid) && ps.some((p) => p.port === port));
    if (server) return server[0];
  }
  return groupIds.find(isAgent) ?? null;
}

export async function sendPageErrors(paneId: SessionId): Promise<void> {
  const st = useApp.getState();
  const meta = st.persisted.sessions.find((m) => m.id === paneId);
  const url = getNav(paneId)?.url ?? meta?.url ?? null;
  const errors = await ipc.browserPageErrors(paneId, false).catch(() => [] as string[]);
  if (errors.length === 0) {
    notify("info", t("pageErrors.none"));
    return;
  }
  const target = agentFor(paneId, url, st.persisted.sessions, (id) => isLive(useApp.getState().runtime[id]), usePorts.getState().bySession, findGroupOf(paneId)?.group.sessionIds ?? []);
  if (!target) {
    notify("warn", t("pageErrors.noAgent"));
    return;
  }
  // Only into a prompt that is waiting for a new request: Enter would answer a permission question.
  if (!(await readyToType(target))) {
    notify("warn", t("pageErrors.notReady"));
    return;
  }
  const text = errorsMessage(url, errors);
  const name = st.persisted.sessions.find((m) => m.id === target)?.name ?? "";
  // The page decides what these messages say: you see exactly what will be typed before it is.
  const ok = await confirmDialog({
    title: t("pageErrors.confirmTitle", { name }),
    message: text.length > 1200 ? `${text.slice(0, 1200)}…` : text,
    confirmLabel: t("pageErrors.confirm"),
  });
  if (!ok) return;
  // The dialog can stay open for a while: the agent may have reached a question meanwhile.
  if (!(await readyToType(target))) {
    notify("warn", t("pageErrors.notReady"));
    return;
  }
  await ipc.sessionWrite(target, text);
  await new Promise((r) => setTimeout(r, 80));
  // The errors' own words are on screen now: only the state is checked again before Enter.
  if (!readyForInput(target)) {
    notify("warn", t("pageErrors.notReady"));
    return;
  }
  await ipc.sessionWrite(target, "\r");
  await ipc.browserPageErrors(paneId, true).catch(() => {});
  notify("info", t("pageErrors.sent", { count: errors.length, name }), 4000);
}
