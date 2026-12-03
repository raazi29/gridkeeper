// Turn ledger: what each agent changed in one turn, reviewable and undoable, for every agent CLI
// (src-tauri/src/turns.rs, ADR-031). Event-driven, one snapshot at a time:
// - a prompt submitted to an agent pane (Enter, or a line Gridkeeper types) opens a turn with a snapshot of
//   its folder, unless a turn is already open there;
// - the turn closes when the pane goes done / idle / error after working (a permission prompt in between
//   does not close it) or exits; a second snapshot and a review follow;
// - a toast appears only on a finding: a dependency added, a possible key, or files another agent's recent
//   turn also changed.
// Skipped while memory is critically low. Turns live in memory only (last 5 per pane).

import { create } from "zustand";
import { t } from "../i18n";
import { errorMessage, inputObservers, ipc } from "../lib/ipc";
import type { AgentKind, SessionId, SessionMeta, TurnReview, TurnSnapshot, TurnUndoResult } from "../lib/types";
import { isLive, useApp } from "../store/appStore";
import { hookWaitReason, useAttention } from "../store/attention";
import { useMemGuard } from "../store/memguard";
import { actionToast, confirmDialog } from "../store/uiStore";
import { menuOnScreen, screenTail } from "../terminal/screen";
import { looksLikeQuestion } from "./starterPrompt";
import { notify } from "./notify";

const AGENTS: AgentKind[] = ["claude", "codex", "generic"];
const KEEP = 5;
const OVERLAP_WINDOW_MS = 2 * 3600_000;
/** A turn that never shows work within this long (a prompt answered instantly, a menu) is dropped. */
const NO_WORK_MS = 90_000;
/** After a line is submitted, the agent may take this long to start: undo waits it out (undoBlocker). */
const STARTING_MS = 15_000;

export interface Turn {
  id: string;
  paneId: SessionId;
  from: TurnSnapshot;
  to: TurnSnapshot;
  review: TurnReview;
  /** Other panes whose recent turns changed some of the same files. */
  overlaps: { paneId: SessionId; name: string; files: string[] }[];
  /** After an undo: the state just before it and just after it (for a redo). */
  undone?: { before: TurnSnapshot; after: TurnSnapshot };
  /** Other panes that worked in the same folder during this turn: its changes may include theirs. */
  shared?: string[];
}

export const useTurns = create<{ byPane: Record<SessionId, Turn[]>; viewing: string | null }>(() => ({ byPane: {}, viewing: null }));

interface OpenTurn {
  from: Promise<TurnSnapshot | null>;
  /** Known once the first snapshot is in. */
  root?: string;
  sawWorking: boolean;
  at: number;
}
/** Folders where a snapshot took too long: not recorded again this session. */
const slowRoots = new Set<string>();
const SLOW_MS = 5000;
const open = new Map<SessionId, OpenTurn>();
let seq = 0;

// ---- pure helpers -------------------------------------------------------------------------------------------

/** Whether a pane's turns are tracked (pure). */
export function trackable(m: SessionMeta | undefined, enabled: boolean): m is SessionMeta {
  return enabled && !!m && AGENTS.includes(m.agent) && !m.remote && !!m.cwd;
}

/** Whether typed data submits a line (pure). Bracketed pastes and plain keys don't. */
export const submits = (data: string): boolean => data.includes("\r") && !data.startsWith("\u001b[200~");

/** Other panes' recent turns in the same repository that changed some of these files (pure). */
export function findOverlaps(turn: Pick<Turn, "paneId" | "to" | "review">, all: Record<SessionId, Turn[]>, names: Record<SessionId, string>, now: number): Turn["overlaps"] {
  const mine = new Set(turn.review.files.map((f) => f.path));
  const out: Turn["overlaps"] = [];
  for (const [paneId, turns] of Object.entries(all)) {
    if (paneId === turn.paneId) continue;
    const shared = new Set<string>();
    for (const o of turns) {
      // Same checkout: the same files on disk, so not an overlap between branches (see sharedWith).
      if (o.undone || o.to.common !== turn.to.common || norm(o.to.root) === norm(turn.to.root) || now - o.to.at > OVERLAP_WINDOW_MS) continue;
      for (const f of o.review.files) if (mine.has(f.path)) shared.add(f.path);
    }
    if (shared.size) out.push({ paneId, name: names[paneId] ?? paneId.slice(0, 8), files: [...shared].sort() });
  }
  return out;
}

/** A path for comparison: forward slashes, lower case, no trailing slash (pure). */
export const norm = (p: string): string => p.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();

/**
 * Other panes that worked in the same checkout while this turn ran (pure): a snapshot is of the folder, so the
 * turn's changes may include theirs. `openRoots` = panes with a turn still open, by root.
 */
export function sharedWith(turn: Pick<Turn, "paneId" | "from" | "to">, all: Record<SessionId, Turn[]>, openRoots: [SessionId, string][], names: Record<SessionId, string>): string[] {
  const root = norm(turn.to.root);
  const ids = new Set<SessionId>();
  for (const [paneId, turns] of Object.entries(all)) {
    if (paneId === turn.paneId) continue;
    if (turns.some((o) => norm(o.to.root) === root && o.from.at < turn.to.at && o.to.at > turn.from.at)) ids.add(paneId);
  }
  for (const [paneId, r] of openRoots) if (paneId !== turn.paneId && norm(r) === root) ids.add(paneId);
  return [...ids].map((id) => names[id] ?? id.slice(0, 8)).sort();
}

/** Whether a turn has something worth a toast (pure). */
export const hasFindings = (t: Pick<Turn, "review" | "overlaps">): boolean => t.review.depsAdded.length > 0 || t.review.secrets.length > 0 || t.overlaps.length > 0;

// ---- tracking -----------------------------------------------------------------------------------------------

const metaOf = (id: SessionId) => useApp.getState().persisted.sessions.find((m) => m.id === id);
const enabled = () => useApp.getState().persisted.settings.turnLedger !== false;
const memoryCritical = () => useMemGuard.getState().status?.level === "critical";

const underSlowRoot = (cwd: string) => [...slowRoots].some((r) => (norm(cwd) + "/").startsWith(r + "/"));

/** Snapshot, and stop recording a folder whose snapshots take longer than SLOW_MS. The time is measured in Rust
 *  after the app-wide lock, so many panes submitting at once never mark a healthy folder slow. A snapshot that
 *  fails after SLOW_MS (git's 20 s limit) marks the folder too, so it is not retried on every turn. */
async function timedSnapshot(cwd: string): Promise<TurnSnapshot> {
  const started = Date.now();
  try {
    const s = await ipc.turnSnapshot(cwd);
    if ((s.ms ?? 0) > SLOW_MS) slowRoots.add(norm(s.root));
    return s;
  } catch (e) {
    if (Date.now() - started > SLOW_MS) slowRoots.add(norm(cwd));
    throw e;
  }
}

/** A pane that is waiting at its prompt by its state: idle or done, no hook-reported question (pure over state).
 *  Not enough alone before typing: see readyToType. */
export function readyForInput(id: SessionId): boolean {
  const a = useAttention.getState().sessions[id];
  return isLive(useApp.getState().runtime[id]) && (a?.state === "idle" || a?.state === "done") && !hookWaitReason(a);
}

/** Typing a line there starts a new request, never answers a question. Hooks only report Claude's questions while
 *  the cost meter is on, and nothing reports the startup screens (folder trust, login), so the screen is read too:
 *  the live terminal when the pane has one here, else the output Rust keeps. Unknown counts as asking. */
export async function readyToType(id: SessionId): Promise<boolean> {
  if (!readyForInput(id)) return false;
  const text = screenTail(id)?.join("\n") ?? (await ipc.sessionOutputTail(id, 3000).catch(() => null));
  if (text == null) return false;
  const lines = text.split("\n").filter((l) => l.trim() !== "").slice(-14);
  return !menuOnScreen(lines) && !looksLikeQuestion(lines.join("\n")) && readyForInput(id);
}

function onInput(id: SessionId, data: string) {
  if (!submits(data) || open.has(id)) return;
  const m = metaOf(id);
  if (!trackable(m, enabled()) || memoryCritical() || !isLive(useApp.getState().runtime[id]) || underSlowRoot(m.cwd)) return;
  const entry: OpenTurn = { from: Promise.resolve(null), sawWorking: false, at: Date.now() };
  // Not a git folder, git missing: no ledger for this turn.
  entry.from = timedSnapshot(m.cwd).then((s) => ((entry.root = s.root), s)).catch(() => null);
  open.set(id, entry);
}

async function close(id: SessionId) {
  const o = open.get(id);
  open.delete(id);
  const m = metaOf(id);
  if (!o || !m) return;
  const from = await o.from;
  if (!from || memoryCritical()) return;
  try {
    const to = await timedSnapshot(m.cwd);
    if (to.tree === from.tree) return; // nothing changed on disk
    const review = await ipc.turnReview(from, to);
    const st = useTurns.getState();
    const names = Object.fromEntries(useApp.getState().persisted.sessions.map((s) => [s.id, s.name]));
    const turn: Turn = { id: `turn-${Date.now()}-${seq++}`, paneId: id, from, to, review, overlaps: [] };
    turn.overlaps = findOverlaps(turn, st.byPane, names, Date.now());
    const openRoots = [...open].filter(([, o]) => o.root).map(([pid, o]) => [pid, o.root!] as [SessionId, string]);
    const shared = sharedWith(turn, st.byPane, openRoots, names);
    if (shared.length) turn.shared = shared;
    useTurns.setState({ byPane: { ...st.byPane, [id]: [...(st.byPane[id] ?? []), turn].slice(-KEEP) } });
    if (hasFindings(turn)) {
      const parts = [
        turn.review.depsAdded.length ? t("turns.toastDeps", { count: turn.review.depsAdded.length }) : null,
        turn.review.secrets.length ? t("turns.toastSecrets", { count: turn.review.secrets.length }) : null,
        turn.overlaps.length ? t("turns.toastOverlap", { names: turn.overlaps.map((x) => x.name).join(", ") }) : null,
      ].filter(Boolean);
      actionToast({ kind: "warn", message: t("turns.toastTitle", { name: m.name }), detail: parts.join(" · "), action: { label: t("turns.review"), run: () => openTurn(turn.id) } }, 15000);
    }
  } catch {
    /* a git failure only costs this turn's entry */
  }
}

/** Starts the ledger once at boot. */
export function installTurnLedger(): void {
  inputObservers.add(onInput);
  let prev: Record<SessionId, string | undefined> = {};
  useAttention.subscribe((s) => {
    const now = Date.now();
    for (const [id, o] of open) {
      const state = s.sessions[id]?.state;
      if (state === "working") o.sawWorking = true;
      else if (o.sawWorking && state !== prev[id] && (state === "done" || state === "idle" || state === "error")) void close(id);
      else if (!o.sawWorking && now - o.at > NO_WORK_MS) open.delete(id);
    }
    prev = Object.fromEntries(Object.entries(s.sessions).map(([id, a]) => [id, a?.state]));
  });
  // An exit ends the turn too (a crash, /exit).
  useApp.subscribe((s) => {
    for (const id of open.keys()) if (open.get(id)!.sawWorking && !isLive(s.runtime[id])) void close(id);
  });
}

// ---- review dialog and undo ---------------------------------------------------------------------------------

export function findTurn(turnId: string): Turn | undefined {
  for (const list of Object.values(useTurns.getState().byPane)) {
    const hit = list.find((x) => x.id === turnId);
    if (hit) return hit;
  }
  return undefined;
}

export const lastTurn = (paneId: SessionId): Turn | undefined => useTurns.getState().byPane[paneId]?.slice(-1)[0];
export const openTurn = (turnId: string) => useTurns.setState({ viewing: turnId });
export const closeTurnView = () => useTurns.setState({ viewing: null });

/** Why undo can't run now, or null. Agents working in the same folder would race the restore. */
export function undoBlocker(turn: Turn): string | null {
  const root = norm(turn.to.root);
  const attn = useAttention.getState().sessions;
  // A turn still being recorded counts as working: it has just been submitted (the agent has not started yet),
  // or the agent stopped but the closing snapshot is not taken. Files changed now would be credited to it.
  const recording = (id: SessionId) => {
    const o = open.get(id);
    return !!o && (o.sawWorking || Date.now() - o.at < STARTING_MS);
  };
  const busy = useApp.getState().persisted.sessions.filter((m) => !m.remote && m.cwd && (attn[m.id]?.state === "working" || recording(m.id)) && (norm(m.cwd) + "/").startsWith(root + "/"));
  return busy.length ? t("turns.busy", { names: busy.map((m) => m.name).join(", ") }) : null;
}

function patch(turn: Turn, next: Partial<Turn>) {
  const st = useTurns.getState();
  const list = st.byPane[turn.paneId] ?? [];
  useTurns.setState({ byPane: { ...st.byPane, [turn.paneId]: list.map((x) => (x.id === turn.id ? { ...x, ...next } : x)) } });
}

function report(res: TurnUndoResult): string {
  const base = t("turns.undoDone", { restored: res.restored, removed: res.removed });
  const extra = [res.skipped.length ? t("turns.undoSkipped", { count: res.skipped.length }) : "", res.failed.length ? t("turns.undoFailed", { count: res.failed.length }) : ""].filter(Boolean);
  return [base, ...extra].join(" ");
}

export async function undoTurn(turn: Turn): Promise<void> {
  const m = metaOf(turn.paneId);
  const blocker = undoBlocker(turn);
  if (blocker) return notify("warn", blocker);
  const ok = await confirmDialog({
    title: t("turns.undoTitle", { name: m?.name ?? "" }),
    message: t("turns.undoMessage", { count: turn.review.files.length }),
    detail: [turn.shared?.length ? t("turns.sharedNote", { names: turn.shared.join(", ") }) : "", turn.to.head !== turn.from.head ? t("turns.undoCommits") : ""].filter(Boolean).join(" ") || undefined,
    confirmLabel: t("turns.undo"),
    danger: true,
  });
  if (!ok) return;
  try {
    const res = await ipc.turnUndo(turn.to.root, turn.from, turn.to);
    const after = await ipc.turnSnapshot(turn.to.root);
    patch(turn, { undone: { before: res.backup, after } });
    notify(res.failed.length ? "warn" : "info", report(res), 8000);
    // The agent still believes its edits exist: tell it, only while it sits at its prompt (a line typed into a
    // permission or question prompt would answer it).
    if (m) await tellAgent(m.id, t("turns.tellAgent", { restored: res.restored, removed: res.removed, skipped: res.skipped.length }));
  } catch (e) {
    notify("error", t("turns.undoError", { error: errorMessage(e) }));
  }
}

/** Type a note into the agent, only while it waits for a new request; checked again right before Enter, so a
 *  question that appeared meanwhile keeps the line unsent. */
async function tellAgent(id: SessionId, text: string): Promise<void> {
  if (!(await readyToType(id))) return;
  await ipc.sessionWrite(id, text);
  await new Promise((r) => setTimeout(r, 80));
  // The typed line is on screen now: its own words must not count as a question, so only the state is re-checked.
  if (readyForInput(id)) await ipc.sessionWrite(id, "\r");
}

export async function redoTurn(turn: Turn): Promise<void> {
  if (!turn.undone) return;
  const blocker = undoBlocker(turn);
  if (blocker) return notify("warn", blocker);
  try {
    const res = await ipc.turnUndo(turn.to.root, turn.undone.before, turn.undone.after);
    patch(turn, { undone: undefined });
    notify(res.failed.length ? "warn" : "info", report(res), 8000);
    // The agent was told about the undo: tell it the changes are back, the same way.
    await tellAgent(turn.paneId, t("turns.tellAgentRedo", { restored: res.restored, removed: res.removed, skipped: res.skipped.length }));
  } catch (e) {
    notify("error", t("turns.undoError", { error: errorMessage(e) }));
  }
}
