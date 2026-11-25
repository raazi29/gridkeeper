// Context saver: keep long agent sessions cheap. Every turn re-sends the whole conversation, so a pane at 80 %
// context pays for that on each call. Two ways out, both started by the user:
// - "Hand off & start fresh": the agent writes a short handoff note (goal, done, next, files, decisions) to
//   <project>/.gridkeeper/handoff/<name>.md; once it has finished that turn Gridkeeper asks you, then types
//   /clear and a single line telling the fresh conversation to read the note.
// - "Compact now": after a confirmation, types /compact with instructions on what to keep.
// Claude Code only for now (its /clear and /compact <instructions> are documented; other CLIs differ).
// With the cost meter on, a Claude pane that crosses the threshold gets one suggestion toast per conversation.
// Rules: nothing is typed while the agent is working or asking something (handoffBlocker), /clear only after
// your confirmation, Gridkeeper never reads the transcript or the note (the agent writes and reads it), and
// it is event driven (meter + attention events), no polling.

import { t } from "../i18n";
import { errorMessage, ipc } from "../lib/ipc";
import { slugify } from "../lib/missionDoc";
import type { AgentKind, SessionId, SessionMeter } from "../lib/types";
import { recordActivity, sessionLabelOf } from "../store/activity";
import { isLive, useApp } from "../store/appStore";
import { useAttention, type AttnState } from "../store/attention";
import { useMeter } from "../store/meter";
import { actionToast, confirmDialog } from "../store/uiStore";
import { handoffBlocker } from "./handoff";
import { projectDirOfSession } from "./missionAssign";
import { notify } from "./notify";

// ---- preferences (per machine) --------------------------------------------------------------------

export type ContextSaverMode = "off" | "suggest";
export interface ContextSaverPrefs {
  mode: ContextSaverMode;
  /** Suggest at or above this context percentage. */
  pct: number;
}
export const DEFAULT_PREFS: ContextSaverPrefs = { mode: "suggest", pct: 70 };
const LS_KEY = "gridkeeper.contextSaver";

export function readPrefs(): ContextSaverPrefs {
  try {
    const raw = globalThis.localStorage?.getItem(LS_KEY);
    if (!raw) return DEFAULT_PREFS;
    const v = JSON.parse(raw) as Partial<ContextSaverPrefs>;
    return {
      mode: v.mode === "off" ? "off" : "suggest",
      pct: typeof v.pct === "number" && v.pct >= 30 && v.pct <= 95 ? Math.round(v.pct) : DEFAULT_PREFS.pct,
    };
  } catch {
    return DEFAULT_PREFS;
  }
}

export function writePrefs(p: ContextSaverPrefs): void {
  try {
    globalThis.localStorage?.setItem(LS_KEY, JSON.stringify(p));
  } catch {
    /* storage unavailable: the default applies */
  }
}

// ---- pure helpers (unit-tested) -------------------------------------------------------------------

/** Agents whose CLI has a documented /clear and /compact <instructions>: Claude Code. */
export function supportsContextSaver(agent: AgentKind | null | undefined): agent is "claude" {
  return agent === "claude";
}

export function clearCommand(_agent: "claude"): string {
  return "/clear";
}

/** Where the note goes: the workspace's project folder (its .gridkeeper/ ignores itself), else the pane's cwd. */
export function handoffNotePath(projectDir: string | null, sessionName: string): string {
  const slug = slugify(sessionName) || "agent";
  const rel = `.gridkeeper/handoff/${slug}.md`;
  if (!projectDir) return rel;
  const sep = projectDir.includes("\\") && !projectDir.includes("/") ? "\\" : "/";
  return `${projectDir.replace(/[\\/]+$/, "")}${sep}${rel.split("/").join(sep)}`;
}

export function noteRequestText(notePath: string): string {
  return (
    `Context is getting full, so we will continue in a fresh conversation. Write a handoff note to ${notePath} ` +
    "(create the folder if needed; if .gridkeeper/.gitignore is missing, create it with the single line *). " +
    "Keep it under 60 lines: the goal, what is done, what is next (in order), files touched, decisions and why, " +
    "open questions, and the exact commands to build and test. Do not start new work. Reply only: handoff note written."
  );
}

export function resumeText(notePath: string): string {
  return (
    `Read the handoff note at ${notePath} and continue from it. ` +
    "If .gridkeeper/brain/INDEX.md exists, read it too. Then carry on with the next step listed in the note."
  );
}

export const COMPACT_TEXT =
  "/compact Keep the goal, the current task and next steps, files touched, decisions and their reasons, and " +
  "open questions. Drop raw tool output, logs and file contents that can be read again.";

/**
 * Should `m` (a Claude pane's meter) trigger a suggestion now? Only for data from this app run's launch
 * (status "metered"; a snapshot of an earlier run is "unknown"). `seen` holds conversations already suggested.
 */
export function shouldSuggest(m: SessionMeter | undefined, prefs: ContextSaverPrefs, seen: ReadonlySet<string>): string | null {
  if (prefs.mode === "off" || !m || m.status !== "metered" || m.contextPct == null || m.contextPct < prefs.pct) return null;
  const key = `${m.sessionId}:${m.claudeSessionId ?? "?"}`;
  return seen.has(key) ? null : key;
}

// ---- actions --------------------------------------------------------------------------------------

const ENTER_DELAY_MS = 80;
const TURN_TIMEOUT_MS = 8 * 60 * 1000;
const busy = new Set<SessionId>();

async function typeLine(id: SessionId, text: string): Promise<void> {
  await ipc.sessionWrite(id, text.replace(/[\r\n]+/g, " "));
  await new Promise((r) => setTimeout(r, ENTER_DELAY_MS));
  await ipc.sessionWrite(id, "\r");
}

function log(id: SessionId, level: "info" | "error", message: string, result: string) {
  const l = sessionLabelOf(id);
  recordActivity({ sessionId: id, sessionName: l.name, role: l.role, agent: l.agent, kind: "broadcast", level, message, result });
}

/**
 * Resolves true when the session has worked on the line just sent and finished its turn (idle / done). A
 * permission prompt in between ("waiting", e.g. to allow the file write) is waited through: you answer it in
 * the pane. False on an error state, exit or timeout.
 */
function waitForTurn(id: SessionId, timeoutMs = TURN_TIMEOUT_MS): Promise<boolean> {
  return new Promise((resolve) => {
    let sawWorking = useAttention.getState().sessions[id]?.state === "working";
    const finished = (s: AttnState | undefined) => s === "idle" || s === "done";
    const finish = (ok: boolean) => {
      clearTimeout(timer);
      clearTimeout(fallback);
      unsub();
      unsubApp();
      resolve(ok);
    };
    const unsub = useAttention.subscribe((st) => {
      const s = st.sessions[id]?.state;
      if (s === "working" || s === "waiting") sawWorking = true;
      else if (s === "error") finish(false);
      else if (sawWorking && finished(s)) finish(isLive(useApp.getState().runtime[id]));
    });
    const unsubApp = useApp.subscribe((st, prev) => {
      if (st.runtime[id] !== prev.runtime[id] && !isLive(st.runtime[id])) finish(false);
    });
    const timer = setTimeout(() => finish(false), timeoutMs);
    // An agent that answers before any "working" event reaches us: accept quiet after a short grace period.
    const fallback = setTimeout(() => {
      if (!sawWorking && finished(useAttention.getState().sessions[id]?.state)) finish(true);
    }, 15000);
  });
}

function metaOf(id: SessionId) {
  return useApp.getState().persisted.sessions.find((m) => m.id === id);
}

/** Ask for a handoff note, then (after you confirm) start a fresh conversation that reads it. */
export async function handoffAndStartFresh(id: SessionId): Promise<void> {
  const meta = metaOf(id);
  if (!meta || !supportsContextSaver(meta.agent) || busy.has(id)) return;
  if (!isLive(useApp.getState().runtime[id])) {
    notify("info", t("contextSaver.notRunning", { name: meta.name }));
    return;
  }
  const notePath = handoffNotePath(projectDirOfSession(id), meta.name);
  const ok = await confirmDialog({
    title: t("contextSaver.start.title", { name: meta.name }),
    message: t("contextSaver.start.message", { path: notePath, clear: clearCommand(meta.agent) }),
    confirmLabel: t("contextSaver.start.confirm"),
  });
  if (!ok) return;
  const blocker = await handoffBlocker(id);
  if (blocker) {
    notify("warn", blocker, 6000);
    return;
  }
  busy.add(id);
  try {
    await typeLine(id, noteRequestText(notePath));
    log(id, "info", `asked for a handoff note (${notePath})`, "sent");
    const finished = await waitForTurn(id);
    if (!finished) {
      notify("warn", t("contextSaver.timeout", { name: meta.name }), 8000);
      return;
    }
    const go = await confirmDialog({
      title: t("contextSaver.clear.title", { name: meta.name }),
      message: t("contextSaver.clear.message", { path: notePath, clear: clearCommand(meta.agent) }),
      confirmLabel: t("contextSaver.clear.confirm"),
      danger: true,
    });
    if (!go) return;
    const again = await handoffBlocker(id);
    if (again) {
      notify("warn", again, 6000);
      return;
    }
    await typeLine(id, clearCommand(meta.agent));
    // /clear and /new are instant; give the CLI a moment to redraw its prompt before the next line.
    await new Promise((r) => setTimeout(r, 1500));
    await typeLine(id, resumeText(notePath));
    log(id, "info", `started fresh from ${notePath}`, "handoff");
  } catch (e) {
    log(id, "error", `context saver failed: ${errorMessage(e)}`, "failed");
    notify("error", errorMessage(e));
  } finally {
    busy.delete(id);
  }
}

/** Type /compact with instructions on what to keep (after the usual "is it safe to type" check). */
export async function compactNow(id: SessionId): Promise<void> {
  const meta = metaOf(id);
  if (!meta || !supportsContextSaver(meta.agent) || busy.has(id)) return;
  const ok = await confirmDialog({
    title: t("contextSaver.compact.title", { name: meta.name }),
    message: t("contextSaver.compact.message"),
    detail: COMPACT_TEXT,
    confirmLabel: t("contextSaver.compact.confirm"),
  });
  if (!ok) return;
  const blocker = await handoffBlocker(id);
  if (blocker) {
    notify("warn", blocker, 6000);
    return;
  }
  try {
    await typeLine(id, COMPACT_TEXT);
    log(id, "info", "compact requested", "sent");
  } catch (e) {
    notify("error", errorMessage(e));
  }
}

// ---- watcher --------------------------------------------------------------------------------------

/** Install once (Shell). Subscribes to meter events; one toast per Claude conversation over the threshold. */
export function installContextSaver(): () => void {
  const seen = new Set<string>();
  return useMeter.subscribe((s, prev) => {
    if (s.bySession === prev.bySession) return;
    const prefs = readPrefs();
    if (prefs.mode === "off") return;
    for (const [sid, m] of Object.entries(s.bySession)) {
      if (m === prev.bySession[sid]) continue;
      const key = shouldSuggest(m, prefs, seen);
      if (!key) continue;
      seen.add(key);
      const id = sid as SessionId;
      const meta = metaOf(id);
      if (!meta || meta.agent !== "claude" || !isLive(useApp.getState().runtime[id])) continue;
      actionToast(
        {
          kind: "info",
          message: t("contextSaver.toast.message", { name: meta.name, pct: Math.round(m.contextPct ?? 0) }),
          detail: t("contextSaver.toast.detail"),
          action: { label: t("contextSaver.toast.action"), run: () => void handoffAndStartFresh(id) },
        },
        20000,
      );
    }
  });
}
