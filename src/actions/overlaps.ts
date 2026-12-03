// Overlapping edits: which agents in a workspace are changing the same files, before it turns into a merge
// conflict. On demand only (Mission Control ⋯ menu, command palette): for every distinct checkout the
// workspace's terminal sessions work in, read the files its branch changed against the base (committed)
// plus its uncommitted ones, then list each pair of agents that share files. Read-only git calls, nothing is
// typed into any agent; "Message them…" opens the usual composer with those agents selected.

import { t } from "../i18n";
import { errorMessage, ipc } from "../lib/ipc";
import type { SessionId } from "../lib/types";
import { selectActiveWorkspace, useApp } from "../store/appStore";
import { confirmDialog } from "../store/uiStore";
import { messageSessions } from "./groupActions";
import { evidencePath, pathKey } from "./handoff";
import { notify } from "./notify";

export interface CheckoutFiles {
  /** Sessions working in this checkout (same folder = one entry). */
  ids: SessionId[];
  names: string[];
  files: string[];
}

export interface Overlap {
  a: CheckoutFiles;
  b: CheckoutFiles;
  files: string[];
}

/** Pairs of checkouts that change at least one common file, most shared files first. Pure. */
export function computeOverlaps(list: readonly CheckoutFiles[]): Overlap[] {
  const out: Overlap[] = [];
  const sets = list.map((c) => new Set(c.files.map((f) => f.replace(/\\/g, "/").toLowerCase())));
  for (let i = 0; i < list.length; i++) {
    for (let j = i + 1; j < list.length; j++) {
      const files = list[i].files.filter((f) => sets[j].has(f.replace(/\\/g, "/").toLowerCase()));
      if (files.length) out.push({ a: list[i], b: list[j], files: [...new Set(files)].sort() });
    }
  }
  return out.sort((x, y) => y.files.length - x.files.length);
}

/** One line per pair for the dialog. Pure. */
export function overlapLines(overlaps: readonly Overlap[], maxFiles = 4): string[] {
  return overlaps.map((o) => {
    const shown = o.files.slice(0, maxFiles).join(", ");
    const more = o.files.length > maxFiles ? ` (+${o.files.length - maxFiles})` : "";
    return `${o.a.names.join(" + ")} ↔ ${o.b.names.join(" + ")}: ${shown}${more}`;
  });
}

async function filesOf(path: string): Promise<string[]> {
  const [branch, changes] = await Promise.all([ipc.gitBranchFiles(path, null).catch(() => null), ipc.gitChanges(path).catch(() => null)]);
  const files = new Set<string>();
  for (const f of branch?.files ?? []) files.add(f.path);
  for (const f of changes?.files ?? []) files.add(f.path);
  return [...files];
}

/** Check the active workspace (or `workspaceId`) and show the result. */
export async function checkOverlaps(workspaceId?: string | null): Promise<void> {
  const s = useApp.getState();
  const ws = (workspaceId ? s.persisted.workspaces.find((w) => w.id === workspaceId) : undefined) ?? selectActiveWorkspace(s);
  if (!ws) return;
  const ids = new Set(ws.groups.flatMap((g) => g.sessionIds));
  const metas = s.persisted.sessions.filter((m) => ids.has(m.id) && m.kind !== "browser" && m.agent !== "powershell" && evidencePath(m));
  // Group by checkout (the repository / worktree root), so two agents in subfolders of one checkout are one entry.
  const roots = await Promise.all(
    metas.map(async (m) => {
      const p = evidencePath(m)!;
      try {
        const g = await ipc.gitInfo(p);
        return g.isRepo && g.root ? g.root : null;
      } catch {
        return null;
      }
    }),
  );
  const byPath = new Map<string, { path: string; ids: SessionId[]; names: string[] }>();
  metas.forEach((m, i) => {
    const root = roots[i];
    if (!root) return;
    const k = pathKey(root);
    const e = byPath.get(k) ?? { path: root, ids: [], names: [] };
    e.ids.push(m.id);
    e.names.push(m.name);
    byPath.set(k, e);
  });
  if (byPath.size < 2) {
    notify("info", t("overlaps.needTwo"));
    return;
  }
  let list: CheckoutFiles[];
  try {
    list = await Promise.all([...byPath.values()].map(async (e) => ({ ids: e.ids, names: e.names, files: await filesOf(e.path) })));
  } catch (e) {
    notify("error", errorMessage(e));
    return;
  }
  const overlaps = computeOverlaps(list);
  if (!overlaps.length) {
    notify("info", t("overlaps.none", { count: byPath.size }), 5000);
    return;
  }
  const ok = await confirmDialog({
    title: t("overlaps.title", { count: overlaps.length }),
    message: t("overlaps.message"),
    detail: overlapLines(overlaps).join("\n"),
    confirmLabel: t("overlaps.messageAction"),
    cancelLabel: t("common.close"),
  });
  if (ok) messageSessions([...new Set(overlaps.flatMap((o) => [...o.a.ids, ...o.b.ids]))], t("overlaps.what"));
}
