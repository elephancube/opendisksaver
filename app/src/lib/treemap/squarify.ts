// Squarified treemap layout (Bruls, Huizing, van Wijk). Pure and dependency-free.

export interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface Item<T> {
  value: number;
  data: T;
}

export interface Placed<T> extends Rect {
  data: T;
  value: number;
}

export interface SquarifyOptions {
  /** Inset applied on every side of each output rect. */
  padding?: number;
  /** Rects whose (pre-padding) area is below this are omitted from the output. */
  minArea?: number;
}

/** Worst aspect ratio (>= 1) of a row of areas laid along a side of length `side`. */
export function worstAspect(areas: readonly number[], side: number): number {
  let sum = 0;
  let max = 0;
  let min = Infinity;
  for (const a of areas) {
    sum += a;
    if (a > max) max = a;
    if (a < min) min = a;
  }
  if (!(sum > 0) || !(side > 0) || !(min > 0)) return Infinity;
  const s2 = side * side;
  return Math.max((s2 * max) / (sum * sum), (sum * sum) / (s2 * min));
}

export function squarify<T>(
  items: readonly Item<T>[],
  rect: Rect,
  opts: SquarifyOptions = {},
): Placed<T>[] {
  const padding = Math.max(0, opts.padding ?? 0);
  const minArea = opts.minArea ?? 0;
  const valid = items
    .filter((i) => Number.isFinite(i.value) && i.value > 0)
    .sort((a, b) => b.value - a.value);
  if (valid.length === 0 || !(rect.w > 0) || !(rect.h > 0)) return [];

  let total = 0;
  for (const i of valid) total += i.value;
  const scale = (rect.w * rect.h) / total;
  const areas = valid.map((i) => i.value * scale);

  const out: Placed<T>[] = [];
  let { x, y, w, h } = rect;

  const emit = (idx: number, r: Rect): void => {
    if (r.w * r.h < minArea) return;
    const px = Math.min(padding, r.w / 2);
    const py = Math.min(padding, r.h / 2);
    out.push({
      x: r.x + px,
      y: r.y + py,
      w: r.w - 2 * px,
      h: r.h - 2 * py,
      data: valid[idx].data,
      value: valid[idx].value,
    });
  };

  let start = 0;
  while (start < valid.length) {
    const wide = w >= h;
    const side = wide ? h : w;
    let end = start + 1;
    let best = worstAspect(areas.slice(start, end), side);
    while (end < valid.length) {
      const next = worstAspect(areas.slice(start, end + 1), side);
      if (next > best) break;
      best = next;
      end++;
    }
    const last = end >= valid.length;
    let rowSum = 0;
    for (let i = start; i < end; i++) rowSum += areas[i];
    // Thickness of the row along the long axis; the final row takes all that remains.
    const thick = last ? (wide ? w : h) : Math.min(rowSum / side, wide ? w : h);
    let off = 0;
    for (let i = start; i < end; i++) {
      const len = i === end - 1 ? side - off : (areas[i] / rowSum) * side;
      emit(i, wide ? { x, y: y + off, w: thick, h: len } : { x: x + off, y, w: len, h: thick });
      off += len;
    }
    if (wide) {
      x += thick;
      w -= thick;
    } else {
      y += thick;
      h -= thick;
    }
    start = end;
  }
  return out;
}
