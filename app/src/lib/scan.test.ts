import { describe, expect, it } from 'vitest';
import type { ProgressEvent } from './bindings/ProgressEvent';
import type { ScanSummary } from './bindings/ScanSummary';
import {
  applyEvent,
  formatElapsed,
  initialScanState,
  startFailed,
  startScan,
  usedFraction,
} from './scan';

const snap = { files: 3, dirs: 1, bytesLogical: 10, bytesAllocated: 12, skipped: 1 };
const summary: ScanSummary = {
  elevated: false,
  method: 'walk',
  startedAtMs: 0,
  finishedAtMs: 5,
  durationMs: 5,
  totals: snap,
  skipped: 1,
  skippedByReason: [{ reason: 'accessDenied', count: 1 }],
  notFollowedLinks: 0,
  unexpandedDirs: 0,
  unknownReparse: 0,
  volumeLabel: 'C',
};
const progress: ProgressEvent = { kind: 'progress', scanId: 1, snapshot: snap };

describe('scan state machine', () => {
  it('goes idle -> scanning -> done', () => {
    let s = startScan(initialScanState());
    expect(s.phase).toBe('scanning');
    s = applyEvent(s, progress);
    expect(s.snapshot.files).toBe(3);
    s = applyEvent(s, { kind: 'completed', scanId: 1, summary });
    expect(s.phase).toBe('done');
    expect(s.summary).toBe(summary);
  });

  it('handles cancelled and failed', () => {
    const run = startScan(initialScanState());
    expect(applyEvent(run, { kind: 'cancelled', scanId: 1 }).phase).toBe('cancelled');
    const f = applyEvent(run, {
      kind: 'failed',
      scanId: 1,
      error: { code: 'scan.failed', params: {} },
    });
    expect(f.phase).toBe('failed');
    expect(f.error?.code).toBe('scan.failed');
  });

  it('ignores events when idle, finished, or from another scan', () => {
    expect(applyEvent(initialScanState(), progress).phase).toBe('idle');
    let s = applyEvent(startScan(initialScanState()), progress);
    expect(applyEvent(s, { kind: 'cancelled', scanId: 2 }).phase).toBe('scanning');
    s = applyEvent(s, { kind: 'cancelled', scanId: 1 });
    expect(applyEvent(s, progress).phase).toBe('cancelled');
  });

  it('does not restart while scanning and records start failures', () => {
    const run = startScan(initialScanState());
    expect(startScan(run)).toBe(run);
    expect(startFailed(run, { code: 'scan.busy', params: {} }).phase).toBe('failed');
  });
});

describe('helpers', () => {
  it('formats elapsed time', () => {
    expect(formatElapsed(0)).toBe('0:00');
    expect(formatElapsed(65_000)).toBe('1:05');
    expect(formatElapsed(3_725_000)).toBe('1:02:05');
  });
  it('computes used fraction', () => {
    expect(usedFraction(100, 25)).toBe(0.75);
    expect(usedFraction(0, 0)).toBe(0);
  });
});
