// Continue a Claude conversation on another of your Claude accounts: the usage-limit toast offers it, and the
// session menu has "Continue on account". Gridkeeper stops the pane, copies the conversation's files into the
// other account's folder (account_switch.rs), switches the pane's account and resumes the same conversation
// there, then tells it to continue. Always asked first: whether a plan allows working around its limit with a
// second account is between you and Anthropic's terms.

import { t } from "../i18n";
import { isSignedIn } from "../lib/accounts";
import { errorMessage, ipc } from "../lib/ipc";
import type { ClaudeProfile, SessionId } from "../lib/types";
import { isLive, useApp } from "../store/appStore";
import { confirmDialog } from "../store/uiStore";
import { CONTINUE_AFTER_SWITCH, cancelLimitResume, continueWhenReady } from "./autoContinue";
import { notify } from "./notify";
import { startSession, stopSession, waitForExit } from "./sessions";

export const DEFAULT_ACCOUNT = "default";

/** Claude accounts a pane on `current` could move to: every other one, signed-in ones first (pure). */
export function otherAccounts(profiles: ClaudeProfile[], current: string | null): ClaudeProfile[] {
  const cur = current ?? DEFAULT_ACCOUNT;
  return profiles.filter((p) => p.id !== cur).sort((a, b) => Number(isSignedIn(b)) - Number(isSignedIn(a)));
}

/** Whether a pane can move: a Claude pane on this machine with a pinned conversation (not in background mode). */
export function canSwitch(id: SessionId): boolean {
  const m = useApp.getState().persisted.sessions.find((x) => x.id === id);
  return !!m && m.agent === "claude" && !m.remote && !m.background && !!m.agentSessionId;
}

export async function continueOnAccount(id: SessionId, toProfile: string): Promise<void> {
  const st = useApp.getState();
  const meta = st.persisted.sessions.find((m) => m.id === id);
  const target = st.profiles.find((p) => p.id === toProfile);
  if (!meta || !target || !canSwitch(id)) return;
  const ok = await confirmDialog({
    title: t("accountSwitch.confirmTitle", { name: meta.name, account: target.name }),
    message: t("accountSwitch.confirmMessage", { account: target.name }),
    detail: isSignedIn(target) ? undefined : t("accountSwitch.notSignedIn", { account: target.name }),
    confirmLabel: t("accountSwitch.confirm"),
  });
  if (!ok) return;
  cancelLimitResume(id);
  if (isLive(useApp.getState().runtime[id])) {
    await stopSession(id, false);
    if (!(await waitForExit(id, 6000))) {
      await stopSession(id, true);
      await waitForExit(id, 3000);
    }
  }
  try {
    await ipc.claudeCopyConversation(meta.profileId, toProfile, meta.agentSessionId!);
  } catch (e) {
    notify("error", t("accountSwitch.failed", { error: errorMessage(e) }));
    return;
  }
  useApp.getState().updateSessionMeta(id, { profileId: toProfile });
  const started = await startSession(id, { mode: "continue" }, { bypassMemoryHold: true });
  notify("info", t("accountSwitch.done", { name: meta.name, account: target.name }), 5000);
  if (started) await continueWhenReady(id, CONTINUE_AFTER_SWITCH);
}
