import { api } from './api';
import { isBackendError } from './errors';
import {
  applyEvent,
  initialScanState,
  reset,
  startFailed,
  startScan,
  type ScanState,
} from './scan';
import { results } from './stores/results.svelte';
import { view } from './stores/view.svelte';
import type { ProgressEvent } from './bindings/ProgressEvent';

let state = $state<ScanState>(initialScanState());
let startedAt = $state(0);
let now = $state(0);
let target = $state('');
let timer: ReturnType<typeof setInterval> | null = null;

function stopTimer() {
  if (timer !== null) clearInterval(timer);
  timer = null;
}

function onEvent(event: ProgressEvent) {
  state = applyEvent(state, event);
  if (state.phase === 'scanning') return;
  stopTimer();
  if (state.phase === 'done' && state.scanId !== null && state.summary) {
    results.load(state.scanId, state.summary, target);
    view.show('results');
  }
}

/** Reactive scan controller used by the scan view. */
export const scan = {
  get state() {
    return state;
  },
  /** Mount path of the scan in progress (or the last one). */
  get target() {
    return target;
  },
  get elapsedMs() {
    return Math.max(0, now - startedAt);
  },
  async start(mountPath: string, fast = false) {
    if (state.phase === 'scanning') return;
    results.clear();
    target = mountPath;
    state = startScan(state, fast);
    startedAt = now = Date.now();
    stopTimer();
    timer = setInterval(() => (now = Date.now()), 250);
    try {
      const id = await api.scanStart(mountPath, fast, onEvent);
      if (state.phase === 'scanning' && state.scanId === null) state = { ...state, scanId: id };
    } catch (e) {
      stopTimer();
      const err = isBackendError(e) ? e : { code: 'unknown' };
      state = startFailed(state, { code: err.code, params: err.params ?? {} });
    }
  },
  async cancel() {
    try {
      await api.scanCancel();
    } catch {
      /* the final event reports the outcome */
    }
  },
  dismiss() {
    state = reset();
  },
};
