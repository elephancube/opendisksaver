import type { ScanId } from '../bindings/ScanId';
import type { ScanSummary } from '../bindings/ScanSummary';
import type { SizeMode } from '../bindings/SizeMode';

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
}

const ROOT = 0;

const state = $state<ResultsState>({
  scanId: null,
  summary: null,
  target: '',
  sizeMode: 'allocated',
  focusNode: ROOT,
  selectedNode: null,
});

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

  /** Load a newly completed scan; resets navigation to its root. */
  load(scanId: ScanId, summary: ScanSummary, target = '') {
    state.scanId = scanId;
    state.target = target;
    state.summary = summary;
    state.focusNode = ROOT;
    state.selectedNode = null;
  },
  /** Drop results (e.g. when a new scan starts and old ids become stale). */
  clear() {
    state.scanId = null;
    state.summary = null;
    state.target = '';
    state.focusNode = ROOT;
    state.selectedNode = null;
  },
  /** Drill the treemap into a folder. */
  focus(node: number) {
    state.focusNode = node;
  },
  select(node: number | null) {
    state.selectedNode = node;
  },
};
