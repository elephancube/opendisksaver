import { describe, expect, it } from 'vitest';
import { squarify, worstAspect } from './squarify';

const R = { x: 10, y: 20, w: 800, h: 500 };
const mk = (vals: number[]) => vals.map((value, i) => ({ value, data: i }));
const typical = [500, 300, 200, 120, 90, 60, 40, 30, 20, 10, 8, 5, 3, 2, 1];

describe('squarify', () => {
  it('preserves area', () => {
    const out = squarify(mk(typical), R);
    const sum = out.reduce((s, r) => s + r.w * r.h, 0);
    expect(sum).toBeCloseTo(R.w * R.h, 6);
    const total = typical.reduce((s, v) => s + v, 0);
    for (const r of out) {
      expect((r.w * r.h) / (R.w * R.h)).toBeCloseTo(r.value / total, 9);
    }
  });

  it('keeps rects inside bounds and without overlaps', () => {
    const out = squarify(mk(typical), R);
    const e = 1e-6;
    for (const r of out) {
      expect(r.x).toBeGreaterThanOrEqual(R.x - e);
      expect(r.y).toBeGreaterThanOrEqual(R.y - e);
      expect(r.x + r.w).toBeLessThanOrEqual(R.x + R.w + e);
      expect(r.y + r.h).toBeLessThanOrEqual(R.y + R.h + e);
    }
    for (let i = 0; i < out.length; i++) {
      for (let j = i + 1; j < out.length; j++) {
        const a = out[i];
        const b = out[j];
        const ox = Math.min(a.x + a.w, b.x + b.w) - Math.max(a.x, b.x);
        const oy = Math.min(a.y + a.h, b.y + b.h) - Math.max(a.y, b.y);
        expect(ox > e && oy > e).toBe(false);
      }
    }
  });

  it('beats slice-and-dice on aspect ratio', () => {
    const out = squarify(mk(typical), R);
    const worst = Math.max(...out.map((r) => Math.max(r.w / r.h, r.h / r.w)));
    const total = typical.reduce((s, v) => s + v, 0);
    let sliceWorst = 0;
    for (const v of typical) {
      const w = (v / total) * R.w;
      sliceWorst = Math.max(sliceWorst, Math.max(w / R.h, R.h / w));
    }
    expect(worst).toBeLessThan(sliceWorst);
    expect(worst).toBeLessThan(10);
  });

  it('drops zero, negative and NaN values', () => {
    const out = squarify(mk([5, 0, -3, NaN, Infinity, 5]), R);
    expect(out).toHaveLength(2);
    expect(out.reduce((s, r) => s + r.w * r.h, 0)).toBeCloseTo(R.w * R.h, 6);
  });

  it('handles empty, single and degenerate rects', () => {
    expect(squarify([], R)).toEqual([]);
    expect(squarify(mk([1]), { x: 0, y: 0, w: 0, h: 10 })).toEqual([]);
    const one = squarify(mk([42]), R);
    expect(one).toEqual([{ ...R, data: 0, value: 42 }]);
  });

  it('handles all-equal values and extreme ratios', () => {
    const eq = squarify(mk(Array(7).fill(3)), R);
    expect(eq).toHaveLength(7);
    expect(eq.reduce((s, r) => s + r.w * r.h, 0)).toBeCloseTo(R.w * R.h, 6);
    const ex = squarify(mk([1e12, 1]), R);
    expect(ex).toHaveLength(2);
    expect(ex.reduce((s, r) => s + r.w * r.h, 0)).toBeCloseTo(R.w * R.h, 3);
    for (const r of ex) expect(r.w).toBeGreaterThanOrEqual(0);
  });

  it('handles tiny rects without NaN', () => {
    const out = squarify(mk(typical), { x: 0, y: 0, w: 1e-3, h: 1e-3 });
    for (const r of out) {
      expect(Number.isFinite(r.x + r.y + r.w + r.h)).toBe(true);
    }
  });

  it('sorts descending without mutating input', () => {
    const input = mk([1, 9, 4]);
    const snapshot = JSON.stringify(input);
    const out = squarify(input, R);
    expect(JSON.stringify(input)).toBe(snapshot);
    expect(out.map((r) => r.value)).toEqual([9, 4, 1]);
  });

  it('applies padding and minArea', () => {
    const out = squarify(mk([1]), R, { padding: 2 });
    expect(out[0]).toMatchObject({ x: R.x + 2, y: R.y + 2, w: R.w - 4, h: R.h - 4 });
    const small = squarify(mk([1000, 1]), R, { minArea: 1000 });
    expect(small).toHaveLength(1);
  });
});

describe('worstAspect', () => {
  it('is 1 for a perfect square', () => {
    expect(worstAspect([100], 10)).toBeCloseTo(1, 9);
  });
  it('is Infinity for invalid input', () => {
    expect(worstAspect([], 10)).toBe(Infinity);
    expect(worstAspect([1], 0)).toBe(Infinity);
  });
});
