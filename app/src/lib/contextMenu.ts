/** Pure helpers for the app-wide context menu handling. */

/** Minimal element shape (so the helper is testable without a DOM). */
interface ElementLike {
  tagName?: string;
  isContentEditable?: boolean;
  parentElement?: ElementLike | null;
}

/** True where the native copy/paste menu must stay: text inputs, textareas, contenteditable. */
export function allowsNativeMenu(el: ElementLike | null): boolean {
  for (let cur = el; cur; cur = cur.parentElement ?? null) {
    const tag = cur.tagName?.toUpperCase();
    if (tag === 'TEXTAREA') return true;
    if (tag === 'INPUT') return true;
    if (cur.isContentEditable) return true;
  }
  return false;
}

/** Top-left corner for a menu of `w` x `h` opened at (`x`, `y`), kept inside the viewport. */
export function placeMenu(
  x: number,
  y: number,
  w: number,
  h: number,
  vw: number,
  vh: number,
  margin = 4,
): { x: number; y: number } {
  const maxX = Math.max(margin, vw - w - margin);
  const maxY = Math.max(margin, vh - h - margin);
  return {
    x: Math.min(Math.max(margin, x), maxX),
    y: Math.min(Math.max(margin, y), maxY),
  };
}
