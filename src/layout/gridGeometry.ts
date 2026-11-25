// Pane grid geometry (pure).

import type { LayoutPreset } from "../lib/types";

/**
 * Narrowest useful terminal, in columns. Claude Code and Codex draw a prompt box and a status line sized to
 * the terminal; below about this width they wrap and redraw on top of themselves (text past the edge,
 * doubled lines, a cursor away from the text). An estimate from how they lay out, not a documented limit.
 */
export const MIN_PANE_COLS = 60;

/** Pane width in px for MIN_PANE_COLS at `fontSize` (cell ~0.6 em, plus terminal padding and frame). */
export function minPaneWidth(fontSize: number): number {
  return Math.round(MIN_PANE_COLS * fontSize * 0.6 + 28);
}

/** How many panes fit side by side in `width` px without going under minPaneWidth (at least 1). */
export function maxPanesPerRow(width: number, fontSize: number): number {
  return Math.max(1, Math.floor(width / minPaneWidth(fontSize)));
}

/** `n` split into `rows` rows as evenly as possible, fuller rows first. */
function balanced(n: number, rows: number): number[] {
  const base = Math.floor(n / rows);
  const extra = n % rows;
  return Array.from({ length: rows }, (_, i) => base + (i < extra ? 1 : 0));
}

/**
 * Number of panes in each row, top to bottom. `maxPerRow` (from the group's width, see maxPanesPerRow)
 * wraps side-by-side layouts onto more rows instead of squeezing panes below a usable width.
 */
export function computeRows(preset: LayoutPreset, n: number, maxPerRow = Infinity): number[] {
  if (n <= 0) return [];
  const cap = Math.max(1, Math.floor(maxPerRow));
  if (preset === "rows") return Array.from({ length: n }, () => 1);
  if (preset === "columns") return n <= cap ? [n] : balanced(n, Math.ceil(n / cap));
  // grid: near-square; the last row's panes stretch to fill the width.
  const cols = Math.min(Math.ceil(Math.sqrt(n)), cap);
  const rows = Math.ceil(n / cols);
  const out = Array.from({ length: rows }, () => cols);
  out[rows - 1] = n - cols * (rows - 1);
  return out;
}

/** Split a flat id list into rows according to `computeRows`. */
export function chunkRows<T>(items: readonly T[], preset: LayoutPreset, maxPerRow = Infinity): T[][] {
  const counts = computeRows(preset, items.length, maxPerRow);
  const out: T[][] = [];
  let i = 0;
  for (const c of counts) {
    out.push(items.slice(i, i + c));
    i += c;
  }
  return out;
}

/** Signature of a layout shape; persisted sizes are keyed by it so they only apply to the same shape. */
export function layoutSignature(preset: LayoutPreset, n: number, rows?: readonly number[]): string {
  const base = `${preset}:${n}`;
  // A wrapped shape (narrow window) keeps its own sizes; the unwrapped one keeps the existing key.
  return rows && rows.join("-") !== computeRows(preset, n).join("-") ? `${base}:${rows.join("-")}` : base;
}

/** Key for the outer (vertical, row heights) sizes. */
export function rowsKey(sig: string): string {
  return `${sig}:rows`;
}

/** Key for one row's pane widths. */
export function rowKey(sig: string, row: number): string {
  return `${sig}:r${row}`;
}

/**
 * Validate persisted sizes for `count` panels: must be finite, positive, and sum to ~100.
 * Returns normalized percentages or null when unusable.
 */
export function validSizes(sizes: readonly number[] | undefined, count: number): number[] | null {
  if (!sizes || sizes.length !== count || count === 0) return null;
  if (sizes.some((s) => !Number.isFinite(s) || s <= 0)) return null;
  const sum = sizes.reduce((a, b) => a + b, 0);
  if (Math.abs(sum - 100) > 1) return null;
  return sizes.map((s) => (s * 100) / sum);
}

/** Equal split percentages. */
export function equalSizes(count: number): number[] {
  return Array.from({ length: count }, () => 100 / count);
}
