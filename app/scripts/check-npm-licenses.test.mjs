import { describe, expect, it } from 'vitest';
import { findOffenders, isAllowed } from './check-npm-licenses.mjs';

describe('isAllowed', () => {
  it('accepts allowed single licenses', () => {
    expect(isAllowed('MIT')).toBe(true);
    expect(isAllowed('Apache-2.0 WITH LLVM-exception')).toBe(true);
  });
  it('rejects copyleft and unknown', () => {
    expect(isAllowed('GPL-3.0-only')).toBe(false);
    expect(isAllowed('')).toBe(false);
    expect(isAllowed('UNKNOWN')).toBe(false);
  });
  it('OR passes if any alternative is allowed', () => {
    expect(isAllowed('Apache-2.0 OR MIT')).toBe(true);
    expect(isAllowed('GPL-3.0-only OR MIT')).toBe(true);
    expect(isAllowed('GPL-3.0-only OR LGPL-2.1')).toBe(false);
  });
  it('AND requires all', () => {
    expect(isAllowed('MIT AND ISC')).toBe(true);
    expect(isAllowed('MIT AND GPL-3.0-only')).toBe(false);
    expect(isAllowed('(MIT AND GPL-3.0-only) OR ISC')).toBe(true);
  });
});

describe('findOffenders', () => {
  it('lists packages with disallowed licenses', () => {
    const r = findOffenders({
      MIT: [{ name: 'a', versions: ['1.0.0'] }],
      'GPL-3.0-only': [{ name: 'b', versions: ['2.0.0'] }],
    });
    expect(r).toEqual([{ name: 'b', versions: ['2.0.0'], license: 'GPL-3.0-only' }]);
  });
});
