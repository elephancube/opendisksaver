import type { ErrorPayload } from './bindings/ErrorPayload';
import type { ProgressEvent } from './bindings/ProgressEvent';
import type { ProgressSnapshot } from './bindings/ProgressSnapshot';
import type { ScanId } from './bindings/ScanId';
import type { ScanSummary } from './bindings/ScanSummary';
import type { VolumeEntry } from './bindings/VolumeEntry';

export type ScanPhase = 'idle' | 'scanning' | 'done' | 'cancelled' | 'failed';

export interface ScanState {
  phase: ScanPhase;
  scanId: ScanId | null;
  snapshot: ProgressSnapshot;
  summary: ScanSummary | null;
  error: ErrorPayload | null;
  /** The administrator MFT scan was requested for this scan. */
  fast: boolean;
  /** Why the requested fast scan was replaced by the standard scan (reason code), if it was. */
  fallbackReason: string | null;
  /** The scan itself finished and verdicts are being computed. */
  classifying: boolean;
}

export const EMPTY_SNAPSHOT: ProgressSnapshot = {
  files: 0,
  dirs: 0,
  bytesLogical: 0,
  bytesAllocated: 0,
  skipped: 0,
};

export function initialScanState(): ScanState {
  return {
    phase: 'idle',
    scanId: null,
    snapshot: EMPTY_SNAPSHOT,
    summary: null,
    error: null,
    fast: false,
    fallbackReason: null,
    classifying: false,
  };
}

/** The user pressed Start (`fast`: the administrator scan). Allowed from any non-scanning phase. */
export function startScan(state: ScanState, fast = false): ScanState {
  if (state.phase === 'scanning') return state;
  return { ...initialScanState(), phase: 'scanning', fast };
}

/** The start command itself was rejected (e.g. busy, volume locked). */
export function startFailed(state: ScanState, error: ErrorPayload): ScanState {
  return { ...state, phase: 'failed', error };
}

/** Reduces one backend event; events outside a scan, or from a stale scan, are ignored. */
export function applyEvent(state: ScanState, event: ProgressEvent): ScanState {
  if (state.phase !== 'scanning') return state;
  if (state.scanId !== null && event.scanId !== state.scanId) return state;
  const scanId = event.scanId;
  switch (event.kind) {
    case 'progress':
      return { ...state, scanId, snapshot: event.snapshot };
    case 'fallback':
      // The standard scan restarts from zero under the same scan id.
      return { ...state, scanId, fallbackReason: event.reason, snapshot: EMPTY_SNAPSHOT };
    case 'classifying':
      return { ...state, scanId, classifying: true };
    case 'completed':
      return {
        ...state,
        phase: 'done',
        classifying: false,
        scanId,
        summary: event.summary,
        snapshot: event.summary.totals,
        fallbackReason: event.summary.fallbackReason,
      };
    case 'cancelled':
      return { ...state, phase: 'cancelled', scanId };
    case 'failed':
      return { ...state, phase: 'failed', scanId, error: event.error };
  }
}

/** Back to volume selection (dismiss notice/error). */
export function reset(): ScanState {
  return initialScanState();
}

/** The fast (MFT) scan reads NTFS metadata, so it is offered for unlocked NTFS drives only. */
export function canFastScan(volume: VolumeEntry | undefined): boolean {
  return (
    volume !== undefined &&
    !volume.locked &&
    volume.cloudDrive === null &&
    volume.info.fsKind === 'ntfs'
  );
}

/** Reason codes the backend reports for a fast-scan fallback (`scan.fallback.<code>`). */
export const FALLBACK_REASONS = [
  'uacDeclined',
  'helperMissing',
  'helperUnsafeLocation',
  'helperFailed',
  'unsupportedVolume',
] as const;

/** Formats elapsed milliseconds as `m:ss` or `h:mm:ss`. */
export function formatElapsed(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const ss = String(s).padStart(2, '0');
  return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`;
}

/** Used share of a volume in 0..1 (0 when the total is unknown). */
export function usedFraction(total: number, free: number): number {
  if (total <= 0) return 0;
  return Math.min(1, Math.max(0, (total - free) / total));
}
