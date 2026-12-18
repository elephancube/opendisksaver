import { describe, expect, it } from 'vitest';
import {
  MAX_ENTRIES,
  canBack,
  canForward,
  createHistory,
  goBack,
  goForward,
  visit,
} from './navHistory';

describe('navHistory', () => {
  it('starts without history', () => {
    const h = createHistory(0);
    expect(canBack(h)).toBe(false);
    expect(canForward(h)).toBe(false);
    expect(goBack(h)).toBe(h);
    expect(goForward(h)).toBe(h);
  });

  it('records visits and ignores revisiting the current folder', () => {
    let h = createHistory(0);
    h = visit(h, 5);
    expect(visit(h, 5)).toBe(h);
    h = visit(h, 7);
    expect(h.back).toEqual([0, 5]);
    expect(h.current).toBe(7);
  });

  it('goes back and forward', () => {
    let h = visit(visit(createHistory(0), 5), 7);
    h = goBack(h);
    expect(h.current).toBe(5);
    expect(canForward(h)).toBe(true);
    h = goBack(h);
    expect(h.current).toBe(0);
    expect(canBack(h)).toBe(false);
    h = goForward(goForward(h));
    expect(h.current).toBe(7);
    expect(canForward(h)).toBe(false);
  });

  it('drops the forward list on a new visit', () => {
    let h = goBack(visit(visit(createHistory(0), 5), 7));
    h = visit(h, 9);
    expect(h.forward).toEqual([]);
    expect(h.back).toEqual([0, 5]);
  });

  it('caps the back list', () => {
    let h = createHistory(0);
    for (let i = 1; i <= MAX_ENTRIES + 20; i++) h = visit(h, i);
    expect(h.back).toHaveLength(MAX_ENTRIES);
    expect(h.back[h.back.length - 1]).toBe(MAX_ENTRIES + 19);
  });
});
