// Background mode for Claude panes (opt-in, experimental): the agent runs under Claude Code's own background
// service (`claude --bg`), outside Gridkeeper's process tree, so it keeps working when Gridkeeper closes,
// crashes or the machine's other apps take it down. The pane shows it with `claude attach <id>`; the next
// launch attaches again. Rust side: src-tauri/src/claude_bg.rs (ADR-028).
//
// - Start: attach to the pane's session while it runs; otherwise start a new one that resumes the pane's
//   conversation (a new conversation only on Restart with a fresh one).
// - Stop: `claude stop` (the conversation is kept; Start resumes it in a new background session).
// - Disconnect: only the attach client ends; the agent keeps working.
// - Close: stop and `claude rm` (the conversation stays in `claude --resume`).

import type { BgSession, SessionId, SessionMeta } from "../lib/types";
import { errorMessage, ipc } from "../lib/ipc";
import { useApp } from "../store/appStore";
import { notify } from "./notify";
import { t } from "../i18n";

/** Whether a pane runs in background mode. */
export const isBackground = (m: SessionMeta | undefined | null): boolean => !!m && !!m.background && m.agent === "claude" && !m.remote;

/** The pane's session in Claude Code's list, if it is still there (pure). */
export function listed(list: BgSession[], backgroundId: string | null | undefined): BgSession | null {
  return (backgroundId && list.find((s) => s.id === backgroundId)) || null;
}

/**
 * The background session a start of pane `id` should attach to. Returns its short id; throws when Claude Code
 * could not start one (shown as the pane's start error).
 * - Running: attach to it.
 * - Stopped or gone: a hidden `claude --bg --resume <conversation>` starts a new one. Never attach to a stopped
 *   session: attach would resume it by starting Claude Code's background service from inside the pane's job
 *   object, and closing Gridkeeper would then end every background agent.
 * - `fresh` (only Restart with a new conversation): the old session is removed and a new conversation starts.
 */
export async function ensureBackground(id: SessionId, fresh: boolean): Promise<string> {
  const meta = useApp.getState().persisted.sessions.find((m) => m.id === id);
  if (!meta) throw new Error("closed");
  let conversation = meta.agentSessionId;
  if (meta.backgroundId) {
    const found = fresh ? null : listed(await ipc.claudeBgList(meta.profileId), meta.backgroundId);
    if (found?.live) {
      if (found.sessionId && found.sessionId !== meta.agentSessionId) useApp.getState().updateSessionMeta(id, { agentSessionId: found.sessionId });
      return found.id;
    }
    conversation = found?.sessionId ?? conversation;
    // Its replacement takes over; the conversation itself is kept by Claude Code.
    await ipc.claudeBgStop(meta.profileId, meta.backgroundId, true).catch(() => {});
    useApp.getState().updateSessionMeta(id, { backgroundId: null });
  }
  const started = await ipc.claudeBgStart(meta.profileId, meta.cwd, fresh ? null : conversation, meta.args);
  // Closed while starting: nothing may keep running for a pane that is gone.
  if (!useApp.getState().persisted.sessions.some((m) => m.id === id)) {
    void ipc.claudeBgStop(meta.profileId, started.id, true).catch(() => {});
    throw new Error("closed");
  }
  useApp.getState().updateSessionMeta(id, { backgroundId: started.id, agentSessionId: started.sessionId ?? conversation });
  return started.id;
}

/** Stop (and with `remove`, also forget) a pane's background session; says so when Claude Code could not. */
export async function stopBackground(meta: SessionMeta, remove: boolean): Promise<void> {
  if (!meta.backgroundId) return;
  try {
    await ipc.claudeBgStop(meta.profileId, meta.backgroundId, remove);
  } catch (e) {
    notify("error", t("background.stopFailed", { name: meta.name, error: errorMessage(e) }));
  }
}
