import { api } from '../api';
import type { DuplicateEvent, DuplicateProgressSnapshot, DuplicateSummary, ScanId } from '../api';

/** Phase of duplicate detection for one scan. */
export type DuplicatePhase = 'idle' | 'running' | 'done' | 'cancelled' | 'failed';

interface State {
  /** The scan the detection belongs to. */
  scanId: ScanId | null;
  phase: DuplicatePhase;
  progress: DuplicateProgressSnapshot | null;
  summary: DuplicateSummary | null;
  error: unknown;
  /** Incremented when the result changes (a list reload is needed). */
  version: number;
}

const state = $state<State>({
  scanId: null,
  phase: 'idle',
  progress: null,
  summary: null,
  error: null,
  version: 0,
});

/** Applies one backend event to `s` (exported for tests). */
export function applyDuplicateEvent(
  s: Pick<State, 'phase' | 'progress' | 'summary' | 'error'>,
  event: DuplicateEvent,
): void {
  switch (event.kind) {
    case 'progress':
      if (s.phase === 'running') s.progress = event.progress;
      break;
    case 'finished':
      s.phase = 'done';
      s.summary = event.summary;
      break;
    case 'cancelled':
      s.phase = 'cancelled';
      break;
    case 'failed':
      s.phase = 'failed';
      s.error = event.error;
      break;
  }
}

/** Shared state of the duplicates screen: survives switching between views. */
export const duplicates = {
  get scanId() {
    return state.scanId;
  },
  get phase() {
    return state.phase;
  },
  get progress() {
    return state.progress;
  },
  get summary() {
    return state.summary;
  },
  get error() {
    return state.error;
  },
  get version() {
    return state.version;
  },
  dismissError() {
    state.error = null;
  },
  /** Forgets everything when `scanId` is not the scan the detection belongs to. */
  syncWith(scanId: ScanId | null) {
    if (state.scanId === scanId) return;
    if (state.phase === 'running') void api.duplicatesCancel();
    state.scanId = scanId;
    state.phase = 'idle';
    state.progress = null;
    state.summary = null;
    state.error = null;
    state.version++;
  },
  /** The scan changed on disk (an action ran): lists and plans must be re-read. */
  invalidate() {
    state.version++;
  },
  /** Starts the search unless `scanId` already has a result or is being searched. */
  ensureStarted(scanId: ScanId) {
    this.syncWith(scanId);
    if (state.phase !== 'running' && state.phase !== 'done') void this.start(scanId);
  },
  async start(scanId: ScanId) {
    if (state.phase === 'running') return;
    state.scanId = scanId;
    state.phase = 'running';
    state.progress = null;
    state.summary = null;
    state.error = null;
    try {
      await api.duplicatesStart(scanId, (event) => {
        if (state.scanId !== scanId) return;
        applyDuplicateEvent(state, event);
        if (event.kind === 'finished') state.version++;
      });
    } catch (e) {
      state.phase = 'failed';
      state.error = e;
    }
  },
  async cancel() {
    await api.duplicatesCancel();
  },
};
