import { describe, expect, it } from 'vitest';
import type { TreemapNode } from '../bindings/TreemapNode';
import {
  CLOUD_COLOR,
  fileColor,
  hitTest,
  leafDirColor,
  layoutNested,
  rectFileColor,
  fileCategory,
  textOn,
  tileColor,
  type LayoutRect,
} from './nested';

let nextId = 1;
const file = (size: number, name = 'a.txt'): TreemapNode => ({
  id: nextId++, name, size, kind: 'file', children: [], otherCount: null, cloud: false, onlineOnly: false, cloudBytes: 0,
}); // prettier-ignore
const dir = (children: TreemapNode[]): TreemapNode => ({
  id: nextId++,
  name: 'd',
  size: children.reduce((s, c) => s + c.size, 0),
  kind: 'dir',
  children,
  otherCount: null,
  cloud: false,
  onlineOnly: false,
  cloudBytes: 0,
});
const other = (size: number, n: number): TreemapNode => ({
  id: null, name: '', size, kind: 'other', children: [], otherCount: n, cloud: false, onlineOnly: false, cloudBytes: 0,
}); // prettier-ignore

const tree = dir([
  dir([file(300), file(200), dir([file(50), file(40), other(10, 7)])]),
  dir([file(100), file(100)]),
  file(150),
  file(1),
]);
const R = { x: 0, y: 0, w: 400, h: 300 };

const overlap = (a: LayoutRect, b: LayoutRect) =>
  a.x < b.x + b.w - 1e-6 &&
  b.x < a.x + a.w - 1e-6 &&
  a.y < b.y + b.h - 1e-6 &&
  b.y < a.y + a.h - 1e-6;

describe('layoutNested', () => {
  const rects = layoutNested(tree, R);

  it('emits nested rects with increasing depth', () => {
    expect(rects.some((r) => r.depth === 1)).toBe(true);
    expect(rects.some((r) => r.depth >= 3)).toBe(true);
  });

  it('keeps top-level siblings disjoint and inside the bounds', () => {
    const top = rects.filter((r) => r.depth === 1);
    for (const r of top) {
      expect(r.x).toBeGreaterThanOrEqual(-1e-6);
      expect(r.x + r.w).toBeLessThanOrEqual(R.w + 1e-6);
      expect(r.y + r.h).toBeLessThanOrEqual(R.h + 1e-6);
    }
    for (let i = 0; i < top.length; i++)
      for (let j = i + 1; j < top.length; j++) expect(overlap(top[i], top[j])).toBe(false);
  });

  it('places framed children inside their parent below the header', () => {
    const framed = rects.filter((r) => r.framed);
    expect(framed.length).toBeGreaterThan(0);
    for (const p of framed) {
      const kids = rects.filter(
        (c) =>
          c.depth === p.depth + 1 && c.x >= p.x && c.x < p.x + p.w && c.y >= p.y && c.y < p.y + p.h,
      );
      for (const c of kids) {
        expect(c.x).toBeGreaterThanOrEqual(p.x - 1e-6);
        expect(c.y).toBeGreaterThanOrEqual(p.y + 16 - 1e-6);
        expect(c.x + c.w).toBeLessThanOrEqual(p.x + p.w + 1e-6);
        expect(c.y + c.h).toBeLessThanOrEqual(p.y + p.h + 1e-6);
      }
    }
  });

  it('keeps the other block with its count', () => {
    const o = rects.find((r) => r.kind === 'other');
    expect(o?.otherCount).toBe(7);
    expect(o?.id).toBeNull();
  });

  it('drops rects below the minimum side', () => {
    expect(
      layoutNested(dir([file(1000), file(0.001)]), { x: 0, y: 0, w: 100, h: 100 }),
    ).toHaveLength(1);
  });

  it('returns nothing for empty input or zero area', () => {
    expect(layoutNested(dir([]), R)).toEqual([]);
    expect(layoutNested(tree, { x: 0, y: 0, w: 0, h: 10 })).toEqual([]);
  });
});

describe('hitTest / fileColor', () => {
  it('finds the deepest rect', () => {
    const rects = layoutNested(tree, R);
    const deep = rects.filter((r) => r.depth >= 2 && !r.framed)[0];
    const hit = hitTest(rects, deep.x + deep.w / 2, deep.y + deep.h / 2);
    expect(hit).toBe(deep);
    expect(hitTest(rects, -5, -5)).toBeNull();
  });
  it('is deterministic by extension', () => {
    expect(fileColor('A.JPG')).toBe(fileColor('b.png'));
    expect(fileColor('x.zip')).not.toBe(fileColor('x.png'));
  });
});

describe('cloud colouring', () => {
  it('propagates cloud flags into layout rects and colours them distinctly', () => {
    const cloud: TreemapNode = { ...file(100, 'a.jpg'), cloud: true };
    const online: TreemapNode = { ...file(100, 'b.jpg'), cloud: true, onlineOnly: true };
    const rects = layoutNested(dir([cloud, online, file(100, 'c.jpg')]), {
      x: 0,
      y: 0,
      w: 300,
      h: 100,
    });
    const byName = (n: string) => rects.find((r) => r.name === n)!;
    expect(byName('a.jpg').cloud).toBe(true);
    expect(byName('b.jpg').onlineOnly).toBe(true);
    expect(rectFileColor(byName('a.jpg'))).toBe(CLOUD_COLOR);
    expect(rectFileColor(byName('b.jpg'))).toBe(CLOUD_COLOR);
    expect(rectFileColor(byName('c.jpg'))).toBe(fileColor('c.jpg'));
  });
});

describe('leaf directory colouring', () => {
  it('is neutral without cloud data and tints toward cloud proportionally', () => {
    expect(leafDirColor({ size: 100, cloudBytes: 0 })).toBe('rgb(201, 191, 178)');
    expect(leafDirColor({ size: 100, cloudBytes: 100 })).toBe('rgb(37, 125, 224)');
    expect(leafDirColor({ size: 100, cloudBytes: 500 })).toBe('rgb(37, 125, 224)');
    const half = leafDirColor({ size: 100, cloudBytes: 50 });
    expect(half).not.toBe(leafDirColor({ size: 100, cloudBytes: 0 }));
    expect(half).not.toBe(leafDirColor({ size: 100, cloudBytes: 100 }));
  });
  it('propagates cloudBytes into layout rects', () => {
    const d: TreemapNode = { ...dir([]), size: 100, cloudBytes: 40 };
    const [r] = layoutNested({ ...dir([d]), size: 100 }, { x: 0, y: 0, w: 100, h: 100 });
    expect(r!.cloudBytes).toBe(40);
  });
});

describe('tile palette', () => {
  it('maps extensions to fixed categories and unknown ones to other', () => {
    expect(fileCategory('a.PDF')).toBe('document');
    expect(fileCategory('clip.mp4')).toBe('media');
    expect(fileCategory('x.bin')).toBe('data');
    expect(fileCategory('README')).toBe('otherFile');
    expect(fileColor('a.pdf', 'dark')).toBe(tileColor('document', 'dark'));
    expect(tileColor('onlineOnly')).toBe(tileColor('cloud'));
  });
  it('picks the label colour with the higher contrast', () => {
    expect(textOn('#f2a600')).toBe('#111418');
    expect(textOn('#6a4ce2')).toBe('#ffffff');
    expect(textOn('rgb(201, 191, 178)')).toBe('#111418');
  });
});
