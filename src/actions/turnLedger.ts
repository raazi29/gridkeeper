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
import { useAttention } from "../store/attention";
import { useMemGuard } from "../store/memguard";
import { actionToast, confirmDialog } from "../store/uiStore";
import { notify } from "./notify";

const AGENTS: AgentKind[] = ["claude", "codex", "generic"];
const KEEP = 5;
const OVERLAP_WINDOW_MS = 2 * 3600_000;
/** A turn that never shows work within this long (a prompt answered instantly, a menu) is dropped. */
const NO_WORK_MS = 90_000;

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
}

export const useTurns = create<{ byPane: Record<SessionId, Turn[]>; viewing: string | null }>(() => ({ byPane: {}, viewing: null }));

interface OpenTurn {
  from: Promise<TurnSnapshot | null>;
  sawWorking: boolean;
  at: number;
}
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
      if (o.undone || o.to.common !== turn.to.common || now - o.to.at > OVERLAP_WINDOW_MS) continue;
      for (const f of o.review.files) if (mine.has(f.path)) shared.add(f.path);
    }
    if (shared.size) out.push({ paneId, name: names[paneId] ?? paneId.slice(0, 8), files: [...shared].sort() });
  }
  return out;
}

/** A path for comparison: forward slashes, lower case, no trailing slash (pure). */
export const norm = (p: string): string => p.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();

/** Whether a turn has something worth a toast (pure). */
export const hasFindings = (t: Pick<Turn, "review" | "overlaps">): boolean => t.review.depsAdded.length > 0 || t.review.secrets.length > 0 || t.overlaps.length > 0;

// ---- tracking -----------------------------------------------------------------------------------------------

const metaOf = (id: SessionId) => useApp.getState().persisted.sessions.find((m) => m.id === id);
const enabled = () => useApp.getState().persisted.settings.turnLedger !== false;
const memoryCritical = () => useMemGuard.getState().status?.level === "critical";

function onInput(id: SessionId, data: string) {
  if (!submits(data) || open.has(id)) return;
  const m = metaOf(id);
  if (!trackable(m, enabled()) || memoryCritical() || !isLive(useApp.getState().runtime[id])) return;
  const from = ipc.turnSnapshot(m.cwd).catch(() => null); // not a git folder, git missing: no ledger
  open.set(id, { from, sawWorking: false, at: Date.now() });
}

async function close(id: SessionId) {
  const o = open.get(id);
  open.delete(id);
  const m = metaOf(id);
  if (!o || !m) return;
  const from = await o.from;
  if (!from || memoryCritical()) return;
  try {
    const to = await ipc.turnSnapshot(m.cwd);
    if (to.tree === from.tree) return; // nothing changed on disk
    const review = await ipc.turnReview(from, to);
    const st = useTurns.getState();
    const names = Object.fromEntries(useApp.getState().persisted.sessions.map((s) => [s.id, s.name]));
    const turn: Turn = { id: `turn-${Date.now()}-${seq++}`, paneId: id, from, to, review, overlaps: [] };
    turn.overlaps = findOverlaps(turn, st.byPane, names, Date.now());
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
  const busy = useApp.getState().persisted.sessions.filter((m) => !m.remote && m.cwd && attn[m.id]?.state === "working" && (norm(m.cwd) + "/").startsWith(root + "/"));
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
    detail: turn.to.head !== turn.from.head ? t("turns.undoCommits") : undefined,
    confirmLabel: t("turns.undo"),
    danger: true,
  });
  if (!ok) return;
  try {
    const res = await ipc.turnUndo(turn.to.root, turn.from, turn.to);
    const after = await ipc.turnSnapshot(turn.to.root);
    patch(turn, { undone: { before: res.backup, after } });
    notify(res.failed.length ? "warn" : "info", report(res), 8000);
    // The agent still believes its edits exist: tell it, when it is waiting for input.
    if (m && isLive(useApp.getState().runtime[m.id]) && useAttention.getState().sessions[m.id]?.state !== "working") {
      await ipc.sessionWrite(m.id, t("turns.tellAgent", { restored: res.restored, removed: res.removed, skipped: res.skipped.length }));
      await new Promise((r) => setTimeout(r, 80));
      await ipc.sessionWrite(m.id, "\r");
    }
  } catch (e) {
    notify("error", t("turns.undoError", { error: errorMessage(e) }));
  }
}

export async function redoTurn(turn: Turn): Promise<void> {
  if (!turn.undone) return;
  try {
    const res = await ipc.turnUndo(turn.to.root, turn.undone.before, turn.undone.after);
    patch(turn, { undone: undefined });
    notify(res.failed.length ? "warn" : "info", report(res), 8000);
  } catch (e) {
    notify("error", t("turns.undoError", { error: errorMessage(e) }));
  }
}
