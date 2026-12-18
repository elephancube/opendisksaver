import type { ScanId } from '../bindings/ScanId';
import type { ScanSummary } from '../bindings/ScanSummary';
import type { SizeMode } from '../bindings/SizeMode';
import { api, type Crumb } from '../api';
import { canBack, canForward, createHistory, goBack, goForward, visit } from '../navHistory';
import type { NavHistory } from '../navHistory';

/**
 * Shared state of the results screen. The folder tree and the treemap both read and
 * write it, so selecting a folder in one is reflected in the other.
 *
 * Node ids are only valid for `scanId`; every backend query must pass it.
 */
interface ResultsState {
  /** Scan the node ids below belong to; null before the first completed scan. */
  scanId: ScanId | null;
  /** Summary of that scan (totals, skips, method, elevation). */
  summary: ScanSummary | null;
  /** What was scanned (mount path or folder), as the user chose it. */
  target: string;
  /** Which size the views rank and draw by. */
  sizeMode: SizeMode;
  /** Folder whose contents the treemap draws (drill-down position). */
  focusNode: number;
  /** Currently selected row/rectangle, if any. */
  selectedNode: number | null;
  /** Path from the scan root to `focusNode` (inclusive); empty until loaded. */
  crumbs: Crumb[];
  /** Back/forward history of `focusNode`. */
  history: NavHistory;
}

const ROOT = 0;

const state = $state<ResultsState>({
  scanId: null,
  summary: null,
  target: '',
  sizeMode: 'allocated',
  focusNode: ROOT,
  selectedNode: null,
  crumbs: [],
  history: createHistory(ROOT),
});

let crumbToken = 0;

/** Loads the root-to-focus path of the current folder (ancestors for Up and tree expansion). */
function refreshCrumbs() {
  const token = ++crumbToken;
  const scanId = state.scanId;
  const node = state.focusNode;
  if (scanId === null) {
    state.crumbs = [];
    return;
  }
  api.getBreadcrumbs(scanId, node).then(
    (list) => {
      if (token === crumbToken) state.crumbs = list;
    },
    (e: unknown) => {
      if (token !== crumbToken) return;
      state.crumbs = [];
      if (typeof e === 'object' && e !== null && (e as { code?: unknown }).code === 'scan.stale')
        results.clear();
    },
  );
}

function goTo(node: number) {
  state.focusNode = node;
  refreshCrumbs();
}

export const results = {
  get scanId() {
    return state.scanId;
  },
  get summary() {
    return state.summary;
  },
  get target() {
    return state.target;
  },
  get sizeMode() {
    return state.sizeMode;
  },
  set sizeMode(mode: SizeMode) {
    state.sizeMode = mode;
  },
  get focusNode() {
    return state.focusNode;
  },
  get selectedNode() {
    return state.selectedNode;
  },
  get crumbs() {
    return state.crumbs;
  },
  /** Parent folder of the current folder, or null at the scan root. */
  get parentNode(): number | null {
    const c = state.crumbs;
    return c.length >= 2 && c[c.length - 1]!.id === state.focusNode ? c[c.length - 2]!.id : null;
  },
  get canBack() {
    return canBack(state.history);
  },
  get canForward() {
    return canForward(state.history);
  },

  /** Load a newly completed scan; resets navigation to its root. */
  load(scanId: ScanId, summary: ScanSummary, target = '') {
    state.scanId = scanId;
    state.target = target;
    state.summary = summary;
    state.history = createHistory(ROOT);
    goTo(ROOT);
    state.selectedNode = null;
  },
  /** Drop results (e.g. when a new scan starts and old ids become stale). */
  clear() {
    state.scanId = null;
    state.summary = null;
    state.target = '';
    state.history = createHistory(ROOT);
    goTo(ROOT);
    state.selectedNode = null;
  },
  /** Make `node` the current folder (treemap, tree and breadcrumbs follow) and record it. */
  focus(node: number) {
    if (node === state.focusNode) return;
    state.history = visit(state.history, node);
    goTo(node);
  },
  /** Previous current folder (browser-style Back). */
  back() {
    if (!canBack(state.history)) return;
    state.history = goBack(state.history);
    goTo(state.history.current);
  },
  forward() {
    if (!canForward(state.history)) return;
    state.history = goForward(state.history);
    goTo(state.history.current);
  },
  /** Parent folder of the current folder (recorded in the history). */
  up() {
    const parent = results.parentNode;
    if (parent !== null) results.focus(parent);
  },
  select(node: number | null) {
    state.selectedNode = node;
  },
};
