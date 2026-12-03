// Auto-continue: agents pick their work back up on their own after the things that stop them.
// - After a crash or freeze. Rust leaves a marker file while the app runs (run_marker.rs); finding it at start
//   means the last run never quit normally (crash, a hang that was killed, power loss, a forced shutdown). The
//   Claude and Codex panes that were *working* at that moment (a journal kept here from attention events) are
//   resumed as usual and, once they are ready, told to continue. A toast lists them and can cancel.
// - After an agent crashes (an NTSTATUS / signal exit code, not a normal exit or Ctrl+C) while the app keeps
//   running: restarted with its conversation, and told to continue if it was working. At most 3 per hour each.
// - After a remote connection drops (ssh exit 255): reconnected with backoff; tmux kept the agent running.
// - After a usage limit: when a Claude or Codex pane stops with "limit reached … resets 3pm" / "try again in
//   2 hours", it is told to continue a couple of minutes after the reset. The pane says when; Cancel stops it.
// Each part has its own switch (per machine, default on). Event driven: attention and session-state events,
// one timer per scheduled resume; nothing polls.

import { create } from "zustand";
import { t } from "../i18n";
import { isSignedIn } from "../lib/accounts";
import { ipc } from "../lib/ipc";
import type { SessionId, SessionInfo } from "../lib/types";
import { isLive, useApp } from "../store/appStore";
import { useAttention, type AttnState } from "../store/attention";
import { actionToast } from "../store/uiStore";
import { writeLocalNotice } from "../terminal/registry";
import { isBackground } from "./background";
import { startSession } from "./sessions";
import { readyToType } from "./turnLedger";

// ---- preferences (per machine) --------------------------------------------------------------------------

export interface AutoContinuePrefs {
  afterCrash: boolean;
  restartCrashed: boolean;
  afterLimit: boolean;
  reconnectRemote: boolean;
}

export const DEFAULT_AUTO_CONTINUE: AutoContinuePrefs = { afterCrash: true, restartCrashed: true, afterLimit: true, reconnectRemote: true };
const PREFS_KEY = "gridkeeper.autoContinue";

export function readAutoContinuePrefs(): AutoContinuePrefs {
  try {
    const raw = JSON.parse(localStorage.getItem(PREFS_KEY) ?? "null") as Partial<AutoContinuePrefs> | null;
    return { ...DEFAULT_AUTO_CONTINUE, ...(raw && typeof raw === "object" ? raw : {}) };
  } catch {
    return { ...DEFAULT_AUTO_CONTINUE };
  }
}

export function writeAutoContinuePrefs(p: AutoContinuePrefs): void {
  try {
    localStorage.setItem(PREFS_KEY, JSON.stringify(p));
  } catch {
    /* private mode: the defaults apply */
  }
}

// ---- pure rules ---------------------------------------------------------------------------------------------

/** Agents that take "continue" as a prompt. */
export const continuable = (agent: string | null | undefined) => agent === "claude" || agent === "codex";

export const CONTINUE_AFTER_CRASH =
  "Gridkeeper was interrupted (a crash, a freeze or a restart) while you were working. Continue the task from " +
  "where you stopped. Check what is already done before repeating anything.";
export const CONTINUE_AFTER_LIMIT = "The usage limit has reset. Continue the task from where you stopped.";
export const CONTINUE_AFTER_SWITCH =
  "This conversation was moved to another account after a usage limit. Continue the task from where you stopped.";

/**
 * An exit code that means the process was killed or crashed, not that it quit. Windows: NTSTATUS errors
 * (0xC0000005 access violation, 0xC0000409 fail-fast, 0xC0000017 no memory…) except 0xC000013A (Ctrl+C).
 * Unix: SIGABRT, SIGKILL (the OOM killer), SIGSEGV.
 */
export function isCrashExit(code: number | null | undefined): boolean {
  if (code == null) return false;
  const u = code >>> 0;
  if (u >= 0xc0000000 && u !== 0xc000013a) return true;
  return code === 134 || code === 137 || code === 139;
}

/** Restarts allowed in the last hour, oldest first (pure). */
export function allowRestart(history: number[], now: number, max = 3): boolean {
  return history.filter((at) => now - at < 3_600_000).length < max;
}

/** Remote reconnect delays: 5 s, 20 s, 60 s, then every 2 min (pure). */
export function reconnectDelay(attempt: number): number {
  return [5_000, 20_000, 60_000][attempt] ?? 120_000;
}

const MONTHS = "jan feb mar apr may jun jul aug sep oct nov dec".split(" ");
const DAYS = "sun mon tue wed thu fri sat".split(" ");

/**
 * When a usage limit in `text` (the end of a pane's output) resets, as ms epoch, or null (pure; `now` injected).
 * Understands "limit reached|1720000000", "resets 3pm", "resets at 5:30 pm", "resets Mon 10am",
 * "resets Jan 5 at 3pm", "try again in 2 hours 13 minutes", "try again at 3:05 PM". Only text after the last
 * "limit" mention counts, so an old limit far up the buffer is not picked again.
 */
export function parseLimitReset(text: string, now: number): number | null {
  const lower = text.toLowerCase();
  const at = Math.max(lower.lastIndexOf("limit reached"), lower.lastIndexOf("usage limit"), lower.lastIndexOf("hit your limit"), lower.lastIndexOf("limit will reset"));
  if (at < 0) return null;
  const s = lower.slice(at, at + 400);

  const epoch = /limit reached\|(\d{10})/.exec(s);
  if (epoch) return Number(epoch[1]) * 1000;

  const rel = /try again in\s+(?:(\d+)\s*(?:hours?|hrs?|h)\b)?\s*(?:(\d+)\s*(?:minutes?|mins?|m)\b)?/.exec(s);
  if (rel && (rel[1] || rel[2])) return now + (Number(rel[1] ?? 0) * 60 + Number(rel[2] ?? 0)) * 60_000;

  const clock = /(?:resets?|reset at|try again at)\s+(?:at\s+)?(?:(sun|mon|tue|wed|thu|fri|sat)\w*\s+)?(?:(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)\w*\s+(\d{1,2}),?\s+(?:at\s+)?)?(\d{1,2})(?::(\d{2}))?\s*(am|pm)?/.exec(s);
  if (!clock) return null;
  let hour = Number(clock[4]);
  const min = Number(clock[5] ?? 0);
  const ampm = clock[6];
  if (!ampm && !clock[5]) return null; // a bare number is not a time
  if (ampm === "pm" && hour < 12) hour += 12;
  if (ampm === "am" && hour === 12) hour = 0;
  if (hour > 23 || min > 59) return null;
  const d = new Date(now);
  d.setSeconds(0, 0);
  d.setHours(hour, min);
  if (clock[2] && clock[3]) {
    d.setMonth(MONTHS.indexOf(clock[2]), Number(clock[3]));
    if (d.getTime() <= now) d.setFullYear(d.getFullYear() + 1);
    return d.getTime();
  }
  if (clock[1]) {
    const want = DAYS.indexOf(clock[1]);
    let add = (want - d.getDay() + 7) % 7;
    if (add === 0 && d.getTime() <= now) add = 7;
    d.setDate(d.getDate() + add);
    return d.getTime();
  }
  if (d.getTime() <= now) d.setDate(d.getDate() + 1);
  return d.getTime();
}

/** The last `n` non-empty lines (pure): a limit message is what the agent printed last, not text in a diff. */
export function lastLines(text: string, n: number): string {
  return text
    .split(/\r?\n/)
    .map((l) => l.trimEnd())
    .filter((l) => l.trim())
    .slice(-n)
    .join("\n");
}

// ---- working journal ------------------------------------------------------------------------------------

const JOURNAL_KEY = "gridkeeper.workingJournal";
/** Last time each session was seen working (this run). */
const lastWorking = new Map<SessionId, number>();

function writeJournal(ids: SessionId[]) {
  try {
    localStorage.setItem(JOURNAL_KEY, JSON.stringify(ids));
  } catch {
    /* ignore */
  }
}

/** Sessions that were working when the previous run's journal was last written. */
export function readJournal(): Set<SessionId> {
  try {
    const v = JSON.parse(localStorage.getItem(JOURNAL_KEY) ?? "[]");
    return new Set(Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []);
  } catch {
    return new Set();
  }
}

/** Ids working now (pure over the attention map). */
export function workingIds(sessions: Record<SessionId, { state: AttnState }>): SessionId[] {
  return Object.entries(sessions)
    .filter(([, a]) => a.state === "working")
    .map(([id]) => id)
    .sort();
}

// ---- waiting for a resumed agent ------------------------------------------------------------------------

/**
 * Resolves true once a (re)started session has printed its startup output (attention "working") and then gone
 * quiet (idle / done) for 1.5 s. A launch still held for memory or waiting in the stagger is waited for. False
 * when it exits after starting, errors, or takes longer than `timeoutMs` (a sign-in or trust prompt that keeps
 * it quiet before any output): nothing is typed then.
 */
function waitUntilReady(id: SessionId, timeoutMs = 10 * 60_000): Promise<boolean> {
  return new Promise((resolve) => {
    let wasLive = false;
    let sawWorking = false;
    let settle: number | null = null;
    let done = false;
    const state = () => useAttention.getState().sessions[id]?.state;
    const check = () => {
      if (done) return;
      const live = isLive(useApp.getState().runtime[id]);
      if (live) wasLive = true;
      else if (wasLive || !useApp.getState().persisted.sessions.some((m) => m.id === id)) return finish(false);
      const s = state();
      if (s === "error") return finish(false);
      if (s === "working") sawWorking = true;
      if (live && sawWorking && (s === "idle" || s === "done")) {
        settle ??= window.setTimeout(() => {
          settle = null;
          const again = state();
          if (again === "idle" || again === "done") finish(true);
        }, 1500);
      } else if (settle != null) {
        window.clearTimeout(settle);
        settle = null;
      }
    };
    const unsubAttn = useAttention.subscribe(check);
    const unsubApp = useApp.subscribe((st, prev) => {
      if (st.runtime[id] !== prev.runtime[id]) check();
    });
    const timer = window.setTimeout(() => finish(false), timeoutMs);
    check();
    function finish(ok: boolean) {
      if (done) return;
      done = true;
      unsubAttn();
      unsubApp();
      window.clearTimeout(timer);
      if (settle != null) window.clearTimeout(settle);
      resolve(ok);
    }
  });
}

async function typeLine(id: SessionId, text: string): Promise<void> {
  await ipc.sessionWrite(id, text);
  await new Promise((r) => setTimeout(r, 80));
  await ipc.sessionWrite(id, "\r");
}

export async function continueWhenReady(id: SessionId, text: string): Promise<void> {
  // Quiet after startup is not enough: a resumed agent can stop at a menu (login, folder trust), and output
  // going quiet there looks the same.
  if (!(await waitUntilReady(id)) || !(await readyToType(id))) {
    writeLocalNotice(id, t("autoContinue.notReady"));
    return;
  }
  await typeLine(id, text);
}

const nameOf = (id: SessionId) => useApp.getState().persisted.sessions.find((m) => m.id === id)?.name ?? id.slice(0, 8);

// ---- after a crash of the whole app ---------------------------------------------------------------------

/**
 * Called once at boot with the sessions `restoreSessions` started. When the previous run ended uncleanly, the
 * Claude / Codex panes among them that were working are told to continue once ready (after a short window in
 * which the toast can cancel).
 */
export function recoverAfterUncleanExit(previousRunUnclean: boolean, started: SessionId[]): void {
  const journal = bootJournal ?? readJournal();
  bootJournal = null;
  const prefs = readAutoContinuePrefs();
  if (!previousRunUnclean || !prefs.afterCrash) return;
  const metas = useApp.getState().persisted.sessions;
  // Background panes are left out: their agent never stopped.
  const ids = started.filter((id) => {
    const m = metas.find((x) => x.id === id);
    return journal.has(id) && continuable(m?.agent) && !isBackground(m);
  });
  if (ids.length === 0) return;
  let cancelled = false;
  actionToast(
    {
      kind: "info",
      message: t("autoContinue.afterCrash", { count: ids.length, names: ids.map(nameOf).join(", ") }),
      detail: t("autoContinue.afterCrashDetail"),
      action: { label: t("common.cancel"), run: () => (cancelled = true) },
    },
    15000,
  );
  // Staggered: after a reboot every working agent comes back at once.
  ids.forEach((id, i) => {
    writeLocalNotice(id, t("autoContinue.paneAfterCrash"));
    void (async () => {
      await new Promise((r) => setTimeout(r, 8000 + i * 4000));
      if (!cancelled) await continueWhenReady(id, CONTINUE_AFTER_CRASH);
    })();
  });
}

// ---- after an agent crash (app still running) -----------------------------------------------------------

const restarts = new Map<SessionId, number[]>();
const MAX_RECONNECTS = 8;
const reconnects = new Map<SessionId, number>();

/** From the session-state handler, for every exit the user did not ask for. Returns true when handled. */
export function onUnexpectedExit(info: SessionInfo): boolean {
  if (info.state.state !== "exited") return false;
  const code = info.state.code;
  const meta = useApp.getState().persisted.sessions.find((m) => m.id === info.id);
  // A background pane's exit is its attach client's: the agent itself keeps running (Start attaches again).
  if (!meta || isBackground(meta)) return false;
  const prefs = readAutoContinuePrefs();

  // Remote: ssh exits 255 when the connection drops; the agent is still in tmux on the server.
  if (meta.remote && code === 255 && prefs.reconnectRemote) {
    // ssh also exits 255 when it never connected (wrong key, host down): only a run that was up for a while
    // resets the count, and at most 8 attempts follow one another.
    const upMs = info.startedAt && info.endedAt ? Date.parse(info.endedAt) - Date.parse(info.startedAt) : 0;
    if (upMs >= 30_000) reconnects.set(info.id, 0);
    const attempt = reconnects.get(info.id) ?? 0;
    if (attempt >= MAX_RECONNECTS) {
      writeLocalNotice(info.id, t("autoContinue.reconnectGaveUp"));
      return true;
    }
    reconnects.set(info.id, attempt + 1);
    const delay = reconnectDelay(attempt);
    writeLocalNotice(info.id, t("autoContinue.reconnecting", { seconds: Math.round(delay / 1000) }));
    window.setTimeout(() => {
      const st = useApp.getState();
      if (st.persisted.sessions.some((m) => m.id === info.id) && !isLive(st.runtime[info.id])) void startSession(info.id, meta.resumeOnRestore);
    }, delay);
    return true;
  }

  if (!prefs.restartCrashed || !continuable(meta.agent) || !isCrashExit(code)) return false;
  const now = Date.now();
  const history = restarts.get(info.id) ?? [];
  if (!allowRestart(history, now)) {
    writeLocalNotice(info.id, t("autoContinue.gaveUp"));
    return false;
  }
  restarts.set(info.id, [...history.filter((at) => now - at < 3_600_000), now]);
  const wasWorking = now - (lastWorking.get(info.id) ?? 0) < 90_000;
  writeLocalNotice(info.id, wasWorking ? t("autoContinue.paneCrashContinue") : t("autoContinue.paneCrashRestart"));
  window.setTimeout(async () => {
    const st = useApp.getState();
    if (!st.persisted.sessions.some((m) => m.id === info.id) || isLive(st.runtime[info.id])) return;
    // Not past the memory hold: these crashes happen at critical memory, and the hold waits for it to recover.
    const ok = await startSession(info.id, { mode: "continue" }, { keepRetryBudget: true });
    if (ok && wasWorking) await continueWhenReady(info.id, CONTINUE_AFTER_CRASH);
  }, 3000);
  return true;
}

// ---- usage limits ---------------------------------------------------------------------------------------

const scheduled = new Map<SessionId, { at: number; timer: number }>();
/** Scheduled usage-limit resumes (ms epoch per pane), for the pane header chip. */
export const useLimitResumes = create<{ at: Record<SessionId, number> }>(() => ({ at: {} }));

function publish() {
  useLimitResumes.setState({ at: Object.fromEntries([...scheduled].map(([id, v]) => [id, v.at])) });
}

export function cancelLimitResume(id: SessionId): void {
  const s = scheduled.get(id);
  if (!s) return;
  window.clearTimeout(s.timer);
  scheduled.delete(id);
  publish();
}

async function checkLimit(id: SessionId): Promise<void> {
  if (scheduled.has(id) || !readAutoContinuePrefs().afterLimit) return;
  const meta = useApp.getState().persisted.sessions.find((m) => m.id === id);
  if (!continuable(meta?.agent)) return;
  const tail = await ipc.sessionOutputTail(id, 3000).catch(() => "");
  const now = Date.now();
  const reset = parseLimitReset(lastLines(tail, 12), now);
  // Ignore a reset in the past or more than 8 days out (a misread).
  if (reset == null || reset <= now - 60_000 || reset - now > 8 * 86_400_000 || scheduled.has(id)) return;
  const at = Math.max(reset, now) + 2 * 60_000;
  const when = new Date(at).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  const timer = window.setTimeout(async () => {
    scheduled.delete(id);
    publish();
    if (!isLive(useApp.getState().runtime[id])) return;
    // Only at a plain prompt: working = someone continued it already; waiting, a hook-reported question or a
    // menu on screen = Enter would answer it.
    if (!(await readyToType(id))) {
      writeLocalNotice(id, t("autoContinue.limitSkipped"));
      return;
    }
    await typeLine(id, CONTINUE_AFTER_LIMIT);
  }, at - now);
  scheduled.set(id, { at, timer });
  publish();
  writeLocalNotice(id, t("autoContinue.paneLimit", { time: when }));
  // Another Claude account signed in: offer to carry on there now instead of waiting (always asked first).
  const st = useApp.getState();
  const other =
    meta?.agent === "claude" && !meta.remote && meta.agentSessionId
      ? st.profiles.find((p) => p.id !== (meta.profileId ?? "default") && isSignedIn(p))
      : undefined;
  actionToast(
    {
      kind: "info",
      message: t("autoContinue.limit", { name: meta?.name ?? id, time: when }),
      action: other
        ? { label: t("accountSwitch.toastAction", { account: other.name }), run: () => void import("./accountSwitch").then((m) => m.continueOnAccount(id, other.id)) }
        : { label: t("common.cancel"), run: () => cancelLimitResume(id) },
    },
    other ? 30000 : 12000,
  );
}

// ---- install --------------------------------------------------------------------------------------------

/** The previous run's journal, read once at install (before this run's attention events rewrite it). */
let bootJournal: Set<SessionId> | null = null;
let installed = false;

export function installAutoContinue(): () => void {
  if (installed) return () => {};
  installed = true;
  bootJournal = readJournal();
  writeJournal([]);
  let journalTimer: number | null = null;
  let lastJournal = "";
  const unsub = useAttention.subscribe((s, prev) => {
    const now = Date.now();
    for (const [id, a] of Object.entries(s.sessions)) {
      const before = prev.sessions[id]?.state;
      if (a.state === "working") {
        lastWorking.set(id, now);
        // Working again (continued by hand or by us): a pending limit resume is moot.
        if (before !== "working") cancelLimitResume(id);
      }
      // A turn ended: look for a usage-limit message at the end of the output.
      if ((a.state === "idle" || a.state === "done" || a.state === "error") && before === "working") void checkLimit(id);
    }
    // The journal is what a crash leaves behind: write it soon after any change, at most twice a second.
    if (journalTimer == null)
      journalTimer = window.setTimeout(() => {
        journalTimer = null;
        const ids = workingIds(useAttention.getState().sessions);
        const key = ids.join(",");
        if (key !== lastJournal) {
          lastJournal = key;
          writeJournal(ids);
        }
      }, 500);
  });
  return () => {
    installed = false;
    unsub();
    if (journalTimer != null) window.clearTimeout(journalTimer);
    for (const id of [...scheduled.keys()]) cancelLimitResume(id);
  };
}
