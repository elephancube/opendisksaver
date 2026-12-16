import { describe, expect, it } from 'vitest';
import {
  flattenTree,
  isExpandable,
  scrollToReveal,
  visibleRange,
  type ChildPage,
  type TreeRowLike,
} from './virtualList';

const dir = (id: number, hasChildren = true): TreeRowLike => ({ id, hasChildren, kind: 'dir' });
const file = (id: number): TreeRowLike => ({ id, hasChildren: false, kind: 'file' });

describe('visibleRange', () => {
  it('covers the viewport with overscan', () => {
    expect(visibleRange(0, 100, 10, 1000, 2)).toEqual({ start: 0, end: 12 });
    expect(visibleRange(500, 100, 10, 1000, 2)).toEqual({ start: 48, end: 62 });
  });
  it('clamps to the total and handles empty input', () => {
    expect(visibleRange(990 * 10, 100, 10, 1000, 5)).toEqual({ start: 985, end: 1000 });
    expect(visibleRange(0, 100, 10, 0)).toEqual({ start: 0, end: 0 });
    expect(visibleRange(0, 0, 10, 50)).toEqual({ start: 0, end: 0 });
    expect(visibleRange(1e9, 100, 10, 50)).toEqual({ start: 50, end: 50 });
  });
  it('renders a bounded window for 1M rows', () => {
    const r = visibleRange(5_000_000, 800, 24, 1_000_000, 8);
    expect(r.end - r.start).toBeLessThan(60);
  });
});

describe('scrollToReveal', () => {
  it('scrolls only when needed', () => {
    expect(scrollToReveal(5, 0, 100, 10)).toBe(0);
    expect(scrollToReveal(20, 0, 100, 10)).toBe(110);
    expect(scrollToReveal(2, 50, 100, 10)).toBe(20);
  });
});

describe('flattenTree', () => {
  const pages = new Map<number, ChildPage<TreeRowLike>>([
    [0, { rows: [dir(1), file(2), dir(3, false)], total: 3 }],
    [1, { rows: [file(4), file(5)], total: 5 }],
  ]);

  it('shows only the root when collapsed', () => {
    const rows = flattenTree(dir(0), new Set(), pages);
    expect(rows.map((r) => r.key)).toEqual(['n0']);
  });
  it('flattens depth-first with depths and a show-more row', () => {
    const rows = flattenTree(dir(0), new Set([0, 1]), pages);
    expect(rows.map((r) => `${r.key}@${r.depth}`)).toEqual([
      'n0@0',
      'n1@1',
      'n4@2',
      'n5@2',
      'm1@2',
      'n2@1',
      'n3@1',
    ]);
    const more = rows.find((r) => r.type === 'more');
    expect(more).toMatchObject({ parent: 1, remaining: 3 });
  });
  it('does not expand non-expandable rows and tolerates missing pages', () => {
    const rows = flattenTree(dir(0), new Set([0, 2, 3, 99]), pages);
    expect(rows).toHaveLength(4);
    const loading = flattenTree(dir(0), new Set([0]), new Map());
    expect(loading).toHaveLength(1);
    expect(isExpandable(file(1))).toBe(false);
  });
  it('handles 200k rows and deep chains quickly', () => {
    const big = new Map<number, ChildPage<TreeRowLike>>();
    const kids: TreeRowLike[] = [];
    for (let i = 1; i <= 200_000; i++) kids.push(file(i));
    big.set(0, { rows: kids, total: kids.length });
    expect(flattenTree(dir(0), new Set([0]), big)).toHaveLength(200_001);

    const deep = new Map<number, ChildPage<TreeRowLike>>();
    const open = new Set<number>();
    for (let i = 0; i < 50_000; i++) {
      deep.set(i, { rows: [dir(i + 1)], total: 1 });
      open.add(i);
    }
    expect(flattenTree(dir(0), open, deep)).toHaveLength(50_001);
  });
});
