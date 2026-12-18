import { describe, expect, it } from 'vitest';
import { DEFAULT_RATIO, clampRatio, ratioFromPointer } from './splitter';

describe('splitter ratio', () => {
  it('keeps a valid ratio unchanged', () => {
    expect(clampRatio(0.6, 1000)).toBe(0.6);
  });
  it('keeps both panes at the minimum width', () => {
    expect(clampRatio(0.05, 1000, 240)).toBeCloseTo(0.24);
    expect(clampRatio(0.99, 1000, 240)).toBeCloseTo(0.76);
  });
  it('centers when the container is too narrow', () => {
    expect(clampRatio(0.9, 400, 240)).toBe(0.5);
  });
  it('falls back to the default for unusable input', () => {
    expect(clampRatio(NaN, 1000)).toBe(DEFAULT_RATIO);
    expect(clampRatio(0.5, 0)).toBe(DEFAULT_RATIO);
  });
  it('converts a pointer position', () => {
    expect(ratioFromPointer(500, 1000)).toBe(0.5);
    expect(ratioFromPointer(10, 1000, 240)).toBeCloseTo(0.24);
  });
});
