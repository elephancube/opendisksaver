import { describe, expect, it } from 'vitest';
import { allowsNativeMenu, placeMenu } from './contextMenu';
import { isMenuKey } from './itemMenu';

describe('allowsNativeMenu', () => {
  it('allows inputs, textareas and contenteditable (also ancestors)', () => {
    expect(allowsNativeMenu({ tagName: 'INPUT' })).toBe(true);
    expect(allowsNativeMenu({ tagName: 'textarea' })).toBe(true);
    expect(
      allowsNativeMenu({
        tagName: 'SPAN',
        parentElement: { tagName: 'DIV', isContentEditable: true },
      }),
    ).toBe(true);
  });
  it('blocks everything else', () => {
    expect(allowsNativeMenu(null)).toBe(false);
    expect(allowsNativeMenu({ tagName: 'DIV', parentElement: { tagName: 'BODY' } })).toBe(false);
  });
});

describe('placeMenu', () => {
  it('keeps a menu that fits where it was opened', () => {
    expect(placeMenu(100, 50, 180, 40, 800, 600)).toEqual({ x: 100, y: 50 });
  });
  it('shifts a menu back inside the viewport', () => {
    expect(placeMenu(790, 590, 180, 40, 800, 600)).toEqual({ x: 616, y: 556 });
  });
  it('never goes negative', () => {
    expect(placeMenu(-5, -5, 900, 700, 800, 600)).toEqual({ x: 4, y: 4 });
  });
});

describe('isMenuKey', () => {
  const k = (
    key: string,
    o: Partial<{ shiftKey: boolean; ctrlKey: boolean; altKey: boolean }> = {},
  ) => isMenuKey({ key, shiftKey: false, ctrlKey: false, altKey: false, ...o });
  it('accepts the Menu key and Shift+F10 only', () => {
    expect(k('ContextMenu')).toBe(true);
    expect(k('F10', { shiftKey: true })).toBe(true);
    expect(k('F10')).toBe(false);
    expect(k('F10', { shiftKey: true, ctrlKey: true })).toBe(false);
    expect(k('Enter')).toBe(false);
  });
});
