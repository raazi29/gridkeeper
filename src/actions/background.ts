// Background mode for Claude panes (opt-in, experimental): the agent runs under Claude Code's own background
// service (`claude --bg`), outside Gridkeeper's process tree, so it keeps working when Gridkeeper closes,
// crashes or the machine's other apps take it down. The pane shows it with `claude attach <id>`; the next
// launch attaches again. Rust side: src-tauri/src/claude_bg.rs (ADR-028).
//
// - Start: attach to the pane's session if Claude Code still lists it (a stopped one resumes on attach),
//   else start one (resuming the pane's conversation unless a fresh one was asked for).
// - Stop: `claude stop` (the conversation is kept; Start attaches and resumes it).
// - Disconnect: only the attach client ends; the agent keeps working.
// - Close: stop and `claude rm` (the conversation stays in `claude --resume`).

import type { BgSession, ResumeMode, SessionId, SessionMeta } from "../lib/types";
import { errorMessage, ipc } from "../lib/ipc";
import { useApp } from "../store/appStore";
import { notify } from "./notify";
import { t } from "../i18n";

/** Whether a pane runs in background mode. */
export const isBackground = (m: SessionMeta | undefined | null): boolean => !!m && !!m.background && m.agent === "claude" && !m.remote;

/** The listed session to attach to, if the pane's session is still there (pure). */
export function attachable(list: BgSession[], backgroundId: string | null | undefined): BgSession | null {
  return (backgroundId && list.find((s) => s.id === backgroundId)) || null;
}

/**
 * The background session a start of pane `id` should attach to: the existing one, or a new one.
 * Returns its short id; throws when Claude Code could not start one (shown as the pane's start error).
 */
export async function ensureBackground(id: SessionId, resume: ResumeMode): Promise<string> {
  const meta = useApp.getState().persisted.sessions.find((m) => m.id === id);
  if (!meta) throw new Error("closed");
  const fresh = resume.mode === "none";
  if (meta.backgroundId) {
    if (fresh) {
      // A new conversation was asked for: the old session goes (its conversation stays resumable).
      await ipc.claudeBgStop(meta.profileId, meta.backgroundId, true).catch(() => {});
      useApp.getState().updateSessionMeta(id, { backgroundId: null });
    } else {
      const found = attachable(await ipc.claudeBgList(meta.profileId), meta.backgroundId);
      if (found) {
        if (found.sessionId && found.sessionId !== meta.agentSessionId) useApp.getState().updateSessionMeta(id, { agentSessionId: found.sessionId });
        return found.id;
      }
    }
  }
  const started = await ipc.claudeBgStart(meta.profileId, meta.cwd, fresh ? null : meta.agentSessionId, meta.args);
  // Closed while starting: nothing may keep running for a pane that is gone.
  if (!useApp.getState().persisted.sessions.some((m) => m.id === id)) {
    void ipc.claudeBgStop(meta.profileId, started.id, true).catch(() => {});
    throw new Error("closed");
  }
  useApp.getState().updateSessionMeta(id, { backgroundId: started.id, agentSessionId: started.sessionId ?? meta.agentSessionId });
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
