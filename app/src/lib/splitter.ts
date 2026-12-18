/** Default share of the results width given to the folder tree (folder 6 : treemap 4). */
export const DEFAULT_RATIO = 0.6;
/** Keyboard step as a share of the total width. */
export const KEY_STEP = 0.02;
/** Smallest width (px) either pane may shrink to. */
export const MIN_PANE_PX = 240;

/**
 * Clamps the folder pane's share so both panes keep at least `minPx`. When the container
 * is too narrow for two minimums the ratio is centered at 0.5.
 */
export function clampRatio(ratio: number, totalPx: number, minPx = MIN_PANE_PX): number {
  if (!(totalPx > 0) || !Number.isFinite(ratio)) return DEFAULT_RATIO;
  const lo = minPx / totalPx;
  const hi = 1 - lo;
  if (lo >= hi) return 0.5;
  return Math.min(hi, Math.max(lo, ratio));
}

/** Ratio for a pointer at `x` px from the container's left edge. */
export function ratioFromPointer(x: number, totalPx: number, minPx = MIN_PANE_PX): number {
  return clampRatio(totalPx > 0 ? x / totalPx : DEFAULT_RATIO, totalPx, minPx);
}
