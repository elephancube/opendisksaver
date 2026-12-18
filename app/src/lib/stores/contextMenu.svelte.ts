import { api } from '../api';
import type { ScanId } from '../bindings/ScanId';

interface MenuState {
  scanId: ScanId;
  node: number;
  x: number;
  y: number;
}

let current = $state<MenuState | null>(null);
let failure = $state.raw<unknown>(null);

/** The open item context menu (folder tree rows and treemap tiles) and its last error. */
export const contextMenu = {
  get open(): MenuState | null {
    return current;
  },
  get error(): unknown {
    return failure;
  },
  show(scanId: ScanId, node: number, x: number, y: number) {
    current = { scanId, node, x, y };
  },
  close() {
    current = null;
  },
  clearError() {
    failure = null;
  },
  /** Open the node in Explorer (the backend resolves the path from the scan). */
  async reveal(scanId: ScanId, node: number) {
    current = null;
    failure = null;
    try {
      await api.revealInExplorer(scanId, node);
    } catch (e) {
      failure = e;
    }
  },
};
