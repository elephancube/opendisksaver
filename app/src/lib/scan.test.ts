import { describe, expect, it } from 'vitest';
import type { ProgressEvent } from './bindings/ProgressEvent';
import type { ScanSummary } from './bindings/ScanSummary';
import { mockApi, mockControl } from './api.mock';
import en from './i18n/locales/en.json';
import ja from './i18n/locales/ja.json';
import {
  FALLBACK_REASONS,
  applyEvent,
  canFastScan,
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
  fallbackReason: null,
  startedAtMs: 0,
  finishedAtMs: 5,
  durationMs: 5,
  totals: snap,
  skipped: 1,
  skippedByReason: [{ reason: 'accessDenied', count: 1 }],
  notFollowedLinks: 0,
  unexpandedDirs: 0,
  unknownReparse: 0,
  orphaned: 0,
  folderOnly: false,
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

describe('fast scan', () => {
  it('remembers the request and clears it on the next plain start', () => {
    const fast = startScan(initialScanState(), true);
    expect(fast.fast).toBe(true);
    expect(fast.fallbackReason).toBeNull();
    expect(startScan(initialScanState()).fast).toBe(false);
  });

  it('shows a fallback notice, restarts the counters and keeps scanning', () => {
    let s = startScan(initialScanState(), true);
    s = applyEvent(s, progress);
    s = applyEvent(s, { kind: 'fallback', scanId: 1, reason: 'uacDeclined' });
    expect(s.phase).toBe('scanning');
    expect(s.fallbackReason).toBe('uacDeclined');
    expect(s.snapshot.files).toBe(0);
    const done = applyEvent(s, {
      kind: 'completed',
      scanId: 1,
      summary: { ...summary, fallbackReason: 'uacDeclined' },
    });
    expect(done.phase).toBe('done');
    expect(done.fallbackReason).toBe('uacDeclined');
  });

  it('marks the classification phase and clears it on completion', () => {
    let s = startScan(initialScanState());
    s = applyEvent(s, progress);
    expect(s.classifying).toBe(false);
    s = applyEvent(s, { kind: 'classifying', scanId: 1 });
    expect(s.phase).toBe('scanning');
    expect(s.classifying).toBe(true);
    const done = applyEvent(s, { kind: 'completed', scanId: 1, summary });
    expect(done.phase).toBe('done');
    expect(done.classifying).toBe(false);
  });

  it('ignores a fallback event outside a scan or from another scan', () => {
    const fb = { kind: 'fallback', scanId: 2, reason: 'helperFailed' } as const;
    expect(applyEvent(initialScanState(), fb).fallbackReason).toBeNull();
    let s = applyEvent(startScan(initialScanState(), true), progress);
    s = applyEvent(s, fb);
    expect(s.fallbackReason).toBeNull();
  });

  it('offers the fast scan for unlocked NTFS drives only', async () => {
    const [c, d] = await mockApi.listVolumes();
    expect(canFastScan(c)).toBe(true);
    expect(canFastScan(d)).toBe(false); // locked ReFS
    expect(canFastScan({ ...c!, info: { ...c!.info, fsKind: 'exFat' } })).toBe(false);
    expect(canFastScan({ ...c!, locked: true })).toBe(false);
    expect(canFastScan(undefined)).toBe(false);
  });

  it('has a message in both languages for every fallback reason', () => {
    for (const reason of FALLBACK_REASONS) {
      expect(en).toHaveProperty(`scan.fallback.${reason}`);
      expect(ja).toHaveProperty(`scan.fallback.${reason}`);
    }
  });

  it('mock api reports the method, and the fallback when configured', async () => {
    const events: ProgressEvent[] = [];
    await mockApi.scanStart('C:\\', true, (e) => events.push(e));
    await new Promise((r) => setTimeout(r, 5));
    expect(events.map((e) => e.kind)).toEqual(['completed']);
    expect(events[0]).toMatchObject({ summary: { method: 'mft', fallbackReason: null } });

    mockControl.fallbackReason = 'helperMissing';
    try {
      events.length = 0;
      await mockApi.scanStart('C:\\', true, (e) => events.push(e));
      await new Promise((r) => setTimeout(r, 5));
      expect(events.map((e) => e.kind)).toEqual(['fallback', 'completed']);
      expect(events[1]).toMatchObject({
        summary: { method: 'walk', fallbackReason: 'helperMissing' },
      });
    } finally {
      mockControl.fallbackReason = null;
    }
  });
});
