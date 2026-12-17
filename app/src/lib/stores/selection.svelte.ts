/* eslint-disable svelte/prefer-svelte-reactivity -- plain Set held in $state.raw and replaced immutably */
import type { Selection } from '../bindings/Selection';

/**
 * What the user picked for a Recycle Bin action in the current scan: nodes from the tree or
 * the rule folders, and whole rules ("select all files of this rule"). Node ids are only valid
 * for `scanId`; picks of another scan are dropped.
 */
let scanId = $state<number | null>(null);
let nodes = $state.raw<ReadonlySet<number>>(new Set());
let rules = $state.raw<ReadonlySet<string>>(new Set());
/** Bumped after an action ran, so views re-query rows (removed flags). */
let version = $state(0);

function ensureScan(id: number) {
  if (scanId !== id) {
    scanId = id;
    nodes = new Set();
    rules = new Set();
  }
}

export const selection = {
  get count(): number {
    return nodes.size + rules.size;
  },
  get version(): number {
    return version;
  },
  hasNode(id: number, scan: number | null): boolean {
    return scan !== null && scanId === scan && nodes.has(id);
  },
  hasRule(id: string, scan: number | null): boolean {
    return scan !== null && scanId === scan && rules.has(id);
  },
  toggleNode(id: number, scan: number) {
    ensureScan(scan);
    const next = new Set(nodes);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    nodes = next;
  },
  toggleRule(id: string, scan: number) {
    ensureScan(scan);
    const next = new Set(rules);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    rules = next;
  },
  /** The picks of `scan` in the backend's shape. */
  toSelection(scan: number): Selection {
    if (scanId !== scan) return { nodes: [], rules: [] };
    return { nodes: [...nodes].sort((a, b) => a - b), rules: [...rules].sort() };
  },
  clear() {
    nodes = new Set();
    rules = new Set();
  },
  /** An action ran: picks are consumed and rows must be re-queried. */
  acted() {
    this.clear();
    version++;
  },
};
