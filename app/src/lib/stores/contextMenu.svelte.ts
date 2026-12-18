import { api } from '../api';
import type { OperationId } from '../bindings/OperationId';
import type { ScanId } from '../bindings/ScanId';

/** What the menu acts on: a scan node, or a history item (path resolved from the journal). */
export type MenuTarget =
  | { kind: 'node'; scanId: ScanId; node: number }
  | { kind: 'history'; opId: OperationId; index: number };

interface MenuState {
  target: MenuTarget;
  x: number;
  y: number;
}

let current = $state.raw<MenuState | null>(null);
let failure = $state.raw<unknown>(null);

/** The open item context menu (all item lists) and its last error. */
export const contextMenu = {
  get open(): MenuState | null {
    return current;
  },
  get error(): unknown {
    return failure;
  },
  show(scanId: ScanId, node: number, x: number, y: number) {
    current = { target: { kind: 'node', scanId, node }, x, y };
  },
  showHistory(opId: OperationId, index: number, x: number, y: number) {
    current = { target: { kind: 'history', opId, index }, x, y };
  },
  close() {
    current = null;
  },
  clearError() {
    failure = null;
  },
  /** Open the target in Explorer (the backend resolves the path itself). */
  async reveal(target: MenuTarget) {
    current = null;
    failure = null;
    try {
      if (target.kind === 'node') await api.revealInExplorer(target.scanId, target.node);
      else await api.historyReveal(target.opId, target.index);
    } catch (e) {
      failure = e;
    }
  },
};
