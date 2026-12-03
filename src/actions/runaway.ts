// Runaway processes (memguard.rs): while memory is short Rust names the largest process an agent started
// (a test run, a dev server, a script that keeps growing; never the agent itself). The memory banner offers
// to stop it; at critical, with "Stop runaway processes" on, Rust stops it itself and says so here.
// Event driven: `memory-stopped` only; nothing polls.

import { t } from "../i18n";
import { ipc, onMemoryStopped } from "../lib/ipc";
import type { Runaway, RunawayStopped } from "../lib/types";
import { useApp } from "../store/appStore";
import { actionToast, confirmDialog } from "../store/uiStore";
import { formatMb } from "../components/util/text";
import { notify } from "./notify";

/** The pane's name, or a short id when the session is gone. */
export function paneNameOf(sessionId: string): string {
  return useApp.getState().persisted.sessions.find((m) => m.id === sessionId)?.name ?? sessionId.slice(0, 8);
}

/** The toast for a stop (pure apart from the lookup of the pane name). */
export function stoppedMessage(e: RunawayStopped, pane: string): string {
  const args = { name: e.runaway.name, size: formatMb(e.runaway.bytes), pane };
  return e.auto ? t("runaway.autoStopped", args) : t("runaway.stopped", args);
}

/** Banner button: confirm, then stop it (Rust checks the pid against a fresh walk). */
export async function stopRunaway(r: Runaway): Promise<void> {
  const pane = paneNameOf(r.sessionId);
  const ok = await confirmDialog({
    title: t("runaway.confirmTitle", { name: r.name }),
    message: t("runaway.confirmMessage", { name: r.name, size: formatMb(r.bytes), pane }),
    confirmLabel: t("runaway.stop"),
    danger: true,
  });
  if (!ok) return;
  try {
    await ipc.memoryStopProcess(r);
  } catch (e) {
    notify("error", t("runaway.failed", { error: String((e as { message?: string })?.message ?? e) }));
  }
}

export function installRunawayNotices(): () => void {
  let off: (() => void) | null = null;
  let disposed = false;
  void onMemoryStopped((e) => {
    actionToast(
      {
        kind: e.auto ? "warn" : "info",
        message: stoppedMessage(e, paneNameOf(e.runaway.sessionId)),
        detail: e.auto ? t("runaway.autoDetail") : undefined,
      },
      e.auto ? 20000 : 6000,
    );
  }).then((u) => {
    if (disposed) u();
    else off = u;
  });
  return () => {
    disposed = true;
    off?.();
  };
}
