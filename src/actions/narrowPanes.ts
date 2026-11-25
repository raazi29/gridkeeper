// Narrow agent panes. Claude Code and Codex draw a prompt box and a status line sized to the terminal; below
// about 60 columns those wrap and redraw on top of themselves. The grid already wraps side-by-side layouts
// onto more rows to stay above that (gridGeometry.maxPanesPerRow), so a pane is only this narrow when the
// window itself is, or a split was dragged that far. Then one tip per group (once per machine) offers to
// maximize the pane. Event driven: the terminal registry reports columns when it fits a pane; no polling.

import { create } from "zustand";
import { t } from "../i18n";
import { MIN_PANE_COLS } from "../layout/gridGeometry";
import type { SessionId } from "../lib/types";
import { useApp } from "../store/appStore";
import { actionToast } from "../store/uiStore";

export const NARROW_COLS = MIN_PANE_COLS;

/** Columns of terminals currently narrower than NARROW_COLS (others are absent). */
export const useNarrowTerminals = create<{ cols: Record<string, number> }>(() => ({ cols: {} }));

/** Called by the terminal registry after a fit (`null` when the terminal is disposed). */
export function noteTerminalCols(id: SessionId, cols: number | null): void {
  const cur = useNarrowTerminals.getState().cols;
  const narrow = cols != null && cols < NARROW_COLS;
  if (narrow ? cur[id] === cols : !(id in cur)) return;
  const next = { ...cur };
  if (narrow) next[id] = cols;
  else delete next[id];
  useNarrowTerminals.setState({ cols: next });
}

/** Whether a narrow pane in a group of `count` panes gets the "maximize" tip. Pure. */
export function shouldOfferMaximize(count: number, maximized: boolean): boolean {
  return !maximized && count >= 2; // one pane: only a wider window helps
}

function groupOf(id: SessionId) {
  for (const w of useApp.getState().persisted.workspaces)
    for (const g of w.groups) if (g.sessionIds.includes(id)) return g;
  return null;
}

// Groups already shown the tip, per machine: a layout kept on purpose is flagged once, not every launch.
const LS_KEY = "gridkeeper.narrowPanesHinted";

function loadHinted(): Set<string> {
  try {
    const v = JSON.parse(globalThis.localStorage?.getItem(LS_KEY) ?? "[]") as unknown;
    return new Set(Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []);
  } catch {
    return new Set();
  }
}

function saveHinted(hinted: Set<string>): void {
  try {
    globalThis.localStorage?.setItem(LS_KEY, JSON.stringify([...hinted].slice(-200)));
  } catch {
    /* storage unavailable: the tip may show again next run */
  }
}

/** Install once (Shell). */
export function installNarrowPaneHint(): () => void {
  const hinted = loadHinted();
  return useNarrowTerminals.subscribe((s, prev) => {
    for (const [sid, cols] of Object.entries(s.cols)) {
      if (prev.cols[sid] !== undefined) continue; // only when a pane first becomes narrow
      const id = sid as SessionId;
      const meta = useApp.getState().persisted.sessions.find((m) => m.id === id);
      if (!meta || (meta.agent !== "claude" && meta.agent !== "codex")) continue;
      const g = groupOf(id);
      if (!g || hinted.has(g.id)) continue;
      if (!shouldOfferMaximize(g.sessionIds.length, !!g.layout.maximized)) continue;
      hinted.add(g.id);
      saveHinted(hinted);
      const gid = g.id;
      actionToast(
        {
          kind: "info",
          message: t("narrowPanes.message", { group: g.name, cols }),
          detail: t("narrowPanes.detail"),
          action: { label: t("narrowPanes.maximize", { name: meta.name }), run: () => useApp.getState().updateLayout(gid, { maximized: id }) },
        },
        20000,
      );
    }
  });
}
