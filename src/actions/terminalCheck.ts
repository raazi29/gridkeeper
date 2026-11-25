// Terminal check (session menu): what a pane measured and sent its process, and the things that make an
// agent's text overlap, run past the edge or repeat: the size never reached the process, a cell width
// measured with a fallback font, or a pane narrower than the agents can draw in. (The process's own size
// is kept by the backend and not read here: this shows what the view last sent.) "Refit"
// re-measures the font, redraws and sends the size again. On demand only; nothing is polled.

import { t } from "../i18n";
import { MIN_PANE_COLS } from "../layout/gridGeometry";
import type { AgentKind, SessionId } from "../lib/types";
import { isLive, useApp } from "../store/appStore";
import { confirmDialog } from "../store/uiStore";
import { CELL_DRIFT_PX, checkTerminal, repairTerminal, type TerminalCheck } from "../terminal/registry";
import { notify } from "./notify";

export type TerminalIssue = "size" | "font" | "cell" | "narrow";

/** Problems in `c` (pure). `live`: the process is running, so the view should have sent it a size. */
export function terminalIssues(c: TerminalCheck, live: boolean, agent: AgentKind | null | undefined): TerminalIssue[] {
  const out: TerminalIssue[] = [];
  // The view sends its size on every fit; 0 while running means it never reached the process (or failed).
  if (live && c.ptyCols === 0) out.push("size");
  if (!c.fontLoaded) out.push("font");
  // xterm's cell vs the face as drawn now; a fallback-measured cell differs by ~0.2 px at 13 px.
  if (c.cellWidth != null && c.fontWidth != null && Math.abs(c.cellWidth - c.fontWidth) > CELL_DRIFT_PX) out.push("cell");
  if ((agent === "claude" || agent === "codex") && c.cols < MIN_PANE_COLS) out.push("narrow");
  return out;
}

const px = (n: number | null) => (n == null ? "?" : n.toFixed(2));

export async function runTerminalCheck(id: SessionId): Promise<void> {
  const st = useApp.getState();
  const meta = st.persisted.sessions.find((m) => m.id === id);
  const c = checkTerminal(id);
  if (!meta || !c) {
    notify("info", t("terminalCheck.notShown"));
    return;
  }
  const live = isLive(st.runtime[id]);
  const issues = terminalIssues(c, live, meta.agent);
  const lines = issues.map((i) =>
    i === "size"
      ? t("terminalCheck.issue.size")
      : i === "font"
        ? t("terminalCheck.issue.font")
        : i === "cell"
          ? t("terminalCheck.issue.cell")
          : t("terminalCheck.issue.narrow", { cols: c.cols, min: MIN_PANE_COLS }),
  );
  const facts = t("terminalCheck.facts", {
    cols: c.cols,
    rows: c.rows,
    ptyCols: c.ptyCols || "—",
    ptyRows: c.ptyRows || "—",
    font: c.fontFamily,
    size: c.fontSize,
    cell: px(c.cellWidth),
    fontWidth: px(c.fontWidth),
    renderer: c.renderer === "webgl" ? "WebGL" : "DOM",
  });
  const ok = await confirmDialog({
    title: t("terminalCheck.title", { name: meta.name }),
    message: issues.length ? t("terminalCheck.problems") : t("terminalCheck.ok"),
    detail: [...lines.map((l) => `• ${l}`), ...(lines.length ? [""] : []), facts].join("\n"),
    confirmLabel: t("terminalCheck.refit"),
    cancelLabel: t("common.close"),
  });
  if (ok) {
    repairTerminal(id);
    notify("info", t("terminalCheck.refitted", { name: meta.name }), 4000);
  }
}
