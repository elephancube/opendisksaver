import type { OperationId } from './bindings/OperationId';
import type { ScanId } from './bindings/ScanId';
import { contextMenu } from './stores/contextMenu.svelte';

/** Parameters of the `itemMenu` action. A missing scan or node disables the menu for the row. */
export interface ItemMenuParams {
  scanId: ScanId | null;
  node: number | null;
}

/** True for the keyboard shortcuts that open a context menu (Menu key, Shift+F10). */
export function isMenuKey(e: {
  key: string;
  shiftKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
}) {
  if (e.key === 'ContextMenu') return true;
  return e.key === 'F10' && e.shiftKey && !e.ctrlKey && !e.altKey;
}

/** Text fields keep the native copy/paste menu (checkboxes and radios do not). */
function keepsNativeMenu(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable || target.tagName === 'TEXTAREA') return true;
  if (target instanceof HTMLInputElement) {
    return target.type !== 'checkbox' && target.type !== 'radio' && target.type !== 'button';
  }
  return false;
}

/** Parameters of the `historyMenu` action (a journal item; the backend resolves the path). */
export interface HistoryMenuParams {
  opId: OperationId | null;
  index: number | null;
}

/**
 * Svelte action: right-click (and Menu key / Shift+F10 from a control inside the row) opens
 * the item context menu for a scan node. Put it on a list row: `use:itemMenu={{ scanId, node }}`.
 * The WebView only passes ids; the backend resolves the path.
 */
export function itemMenu(el: HTMLElement, initial: ItemMenuParams) {
  return attach(el, initial, ({ scanId, node }) =>
    scanId === null || node === null ? null : (x, y) => contextMenu.show(scanId, node, x, y),
  );
}

/** Same as `itemMenu` for a row of one operation's history (`use:historyMenu={{ opId, index }}`). */
export function historyMenu(el: HTMLElement, initial: HistoryMenuParams) {
  return attach(el, initial, ({ opId, index }) =>
    opId === null || index === null ? null : (x, y) => contextMenu.showHistory(opId, index, x, y),
  );
}

type Opener = ((x: number, y: number) => void) | null;

function attach<P>(el: HTMLElement, initial: P, opener: (p: P) => Opener) {
  let params = initial;

  function onContextMenu(e: MouseEvent) {
    const open = opener(params);
    if (!open || keepsNativeMenu(e.target)) return;
    e.preventDefault();
    open(e.clientX, e.clientY);
  }

  function onKeydown(e: KeyboardEvent) {
    const open = opener(params);
    if (!open || !isMenuKey(e) || keepsNativeMenu(e.target)) return;
    e.preventDefault();
    const box = el.getBoundingClientRect();
    open(box.left + 24, box.bottom - 4);
  }

  el.addEventListener('contextmenu', onContextMenu);
  el.addEventListener('keydown', onKeydown);
  return {
    update(next: P) {
      params = next;
    },
    destroy() {
      el.removeEventListener('contextmenu', onContextMenu);
      el.removeEventListener('keydown', onKeydown);
    },
  };
}
