/** Pure helpers for the virtualised folder tree: visible range and tree flattening. */

export interface VisibleRange {
  /** First row index to render (inclusive). */
  start: number;
  /** Last row index to render (exclusive). */
  end: number;
}

/** Rows to render for a fixed-height list, with `overscan` extra rows on each side. */
export function visibleRange(
  scrollTop: number,
  viewportHeight: number,
  rowHeight: number,
  total: number,
  overscan = 5,
): VisibleRange {
  if (total <= 0 || rowHeight <= 0 || viewportHeight <= 0) return { start: 0, end: 0 };
  const first = Math.floor(Math.max(0, scrollTop) / rowHeight);
  const last = Math.ceil((Math.max(0, scrollTop) + viewportHeight) / rowHeight);
  const start = Math.min(total, Math.max(0, first - overscan));
  const end = Math.min(total, Math.max(start, last + overscan));
  return { start, end };
}

/** Scroll offset that brings row `index` fully into view, or `scrollTop` if it already is. */
export function scrollToReveal(
  index: number,
  scrollTop: number,
  viewportHeight: number,
  rowHeight: number,
): number {
  const top = index * rowHeight;
  const bottom = top + rowHeight;
  if (top < scrollTop) return top;
  if (bottom > scrollTop + viewportHeight) return Math.max(0, bottom - viewportHeight);
  return scrollTop;
}

/** Minimal shape the flattener needs from a node row. */
export interface TreeRowLike {
  id: number;
  hasChildren: boolean;
  kind: string;
}

/** Loaded children of one folder. */
export interface ChildPage<R extends TreeRowLike> {
  rows: R[];
  /** Total number of children on the backend. */
  total: number;
}

export type FlatRow<R extends TreeRowLike> =
  | {
      type: 'node';
      key: string;
      row: R;
      depth: number;
      /** Parent node id, or null for the root. */
      parent: number | null;
      /** Parent row (for percent-of-parent), or null for the root. */
      parentRow: R | null;
      expandable: boolean;
      expanded: boolean;
    }
  | {
      type: 'more';
      key: string;
      /** Folder whose next page is requested. */
      parent: number;
      depth: number;
      remaining: number;
    };

export const nodeKey = (id: number) => `n${id}`;
export const moreKey = (id: number) => `m${id}`;

/** A row can be expanded when it is a folder with children (`unexpanded` rows are never walked). */
export function isExpandable(row: TreeRowLike): boolean {
  return row.kind === 'dir' && row.hasChildren;
}

/**
 * Flattens the expanded part of the tree depth-first into display rows. Iterative, so a
 * very deep tree cannot overflow the stack. A folder whose children have not arrived yet
 * is shown expanded with no rows below it.
 */
export function flattenTree<R extends TreeRowLike>(
  root: R,
  expanded: ReadonlySet<number>,
  pages: ReadonlyMap<number, ChildPage<R>>,
): FlatRow<R>[] {
  const out: FlatRow<R>[] = [];
  type Frame = { row: R; depth: number; parent: R | null };
  const stack: (Frame | { more: FlatRow<R> })[] = [{ row: root, depth: 0, parent: null }];
  while (stack.length > 0) {
    const item = stack.pop()!;
    if ('more' in item) {
      out.push(item.more);
      continue;
    }
    const { row, depth, parent } = item;
    const expandable = isExpandable(row);
    const isOpen = expandable && expanded.has(row.id);
    out.push({
      type: 'node',
      key: nodeKey(row.id),
      row,
      depth,
      parent: parent ? parent.id : null,
      parentRow: parent,
      expandable,
      expanded: isOpen,
    });
    if (!isOpen) continue;
    const page = pages.get(row.id);
    if (!page) continue;
    if (page.rows.length < page.total) {
      stack.push({
        more: {
          type: 'more',
          key: moreKey(row.id),
          parent: row.id,
          depth: depth + 1,
          remaining: page.total - page.rows.length,
        },
      });
    }
    for (let i = page.rows.length - 1; i >= 0; i--) {
      stack.push({ row: page.rows[i]!, depth: depth + 1, parent: row });
    }
  }
  return out;
}
