import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { DuplicateEvent, HardlinkSummary, KeepPlan } from './api';
import { mockApi } from './api.mock';
import {
  REQUIRED_HARDLINK_WARNINGS,
  canExecuteHardlink,
  extraHardlinkWarnings,
  fileHints,
  fileRole,
  hardlinkConfirmation,
  hardlinkExcludedMessages,
  hardlinkSkipMessage,
  keepRequest,
  picksFromPlan,
  planUsable,
  recoveryMessage,
  recoveryRetryable,
  share,
  stageFraction,
} from './duplicates';
import { resetMockDuplicates } from './duplicates.mock';
import { translate } from './i18n/core';
import { applyDuplicateEvent, duplicates } from './stores/duplicates.svelte';

const plan = (groups: KeepPlan['groups']): KeepPlan => ({
  groups,
  skipped: [],
  summary: { groups: groups.length, files: 0, freedRecycle: 0, freedHardlink: 0, skipped: 0 },
});

const summary = (over: Partial<HardlinkSummary> = {}): HardlinkSummary => ({
  items: 2,
  logical: 10,
  freed: 10,
  excluded: [],
  warnings: [...REQUIRED_HARDLINK_WARNINGS],
  bulk: null,
  dryRun: false,
  syncDiscoveryIncomplete: false,
  ...over,
});

describe('plan helpers', () => {
  const p = plan([{ group: 3, keep: 1, remove: [2, 4], freedRecycle: 5, freedHardlink: 5 }]);

  it('turns a plan into picks and a request from the manual map', () => {
    expect(picksFromPlan(p)).toEqual([{ group: 3, keep: 1, remove: [2, 4] }]);
    expect(keepRequest('oldest', new Map([[3, 9]]))).toEqual({
      policy: 'oldest',
      groups: null,
      manual: [{ group: 3, keep: 9 }],
    });
  });

  it('knows the role of a file in the plan', () => {
    expect(fileRole(p, 3, 1)).toBe('keep');
    expect(fileRole(p, 3, 4)).toBe('remove');
    expect(fileRole(p, 3, 77)).toBe('none');
    expect(fileRole(p, 8, 1)).toBe('none');
    expect(fileRole(null, 3, 1)).toBe('none');
  });

  it('never calls a plan usable that removes its kept file or removes nothing', () => {
    expect(planUsable(p)).toBe(true);
    expect(planUsable(null)).toBe(false);
    expect(planUsable(plan([]))).toBe(false);
    expect(
      planUsable(plan([{ group: 0, keep: 1, remove: [1, 2], freedRecycle: 0, freedHardlink: 0 }])),
    ).toBe(false);
    expect(
      planUsable(plan([{ group: 0, keep: 1, remove: [], freedRecycle: 0, freedHardlink: 0 }])),
    ).toBe(false);
  });
});

describe('hardlink preview helpers', () => {
  it('needs the acknowledgement, items and a matching typed count', () => {
    expect(canExecuteHardlink(summary(), '', true)).toBe(true);
    expect(canExecuteHardlink(summary(), '', false)).toBe(false);
    expect(canExecuteHardlink(summary({ items: 0 }), '', true)).toBe(false);
    const bulk = {
      expected: '150',
      files: 150,
      logical: 1,
      countThreshold: 100,
      bytesThreshold: 1,
      countExceeded: true,
      bytesExceeded: false,
    };
    expect(canExecuteHardlink(summary({ bulk }), '15', true)).toBe(false);
    expect(canExecuteHardlink(summary({ bulk }), ' 150 ', true)).toBe(true);
    expect(hardlinkConfirmation(summary({ bulk }), ' 150 ')).toBe('150');
    expect(hardlinkConfirmation(summary(), '150')).toBeNull();
  });

  it('blocks real runs, not dry runs, when sync folder discovery was incomplete', () => {
    const s = summary({ syncDiscoveryIncomplete: true });
    expect(canExecuteHardlink(s, '', true)).toBe(false);
    expect(canExecuteHardlink({ ...s, dryRun: true }, '', true)).toBe(true);
  });

  it('lists the four required warnings in en and ja and the extras separately', () => {
    expect(REQUIRED_HARDLINK_WARNINGS).toEqual([
      'editsChangeAll',
      'saveBreaksLink',
      'backupDuplicates',
      'freedAfterEmptying',
    ]);
    for (const w of REQUIRED_HARDLINK_WARNINGS) {
      for (const locale of ['en', 'ja'] as const) {
        expect(translate(locale, `hardlink.warning.${w}`)).not.toContain('hardlink.warning');
      }
    }
    expect(
      extraHardlinkWarnings(
        summary({ warnings: [...REQUIRED_HARDLINK_WARNINGS, 'linkCountsUnknown'] }),
      ),
    ).toEqual(['linkCountsUnknown']);
  });

  it('translates exclusion reasons, refusals and recovery states', () => {
    const x = {
      keep: 1,
      node: 2,
      keepPath: 'a',
      path: 'b',
      reason: 'denied' as const,
      onKeep: false,
      deny: 'systemRoot' as const,
    };
    expect(hardlinkExcludedMessages(x).map((m) => m.key)).toEqual([
      'hardlink.exclude.denied',
      'actions.deny.systemRoot',
    ]);
    expect(hardlinkSkipMessage('contentDiffers').key).toBe('hardlink.refusal.contentDiffers');
    expect(hardlinkSkipMessage('hardlinkDenied').key).toBe('actions.skip.hardlinkDenied');
    expect(hardlinkSkipMessage('nope').key).toBe('actions.unknownCode');
    expect(recoveryMessage({ kind: 'rolledBack' }).message.key).toBe(
      'hardlink.recovery.rolledBack',
    );
    const u = recoveryMessage({ kind: 'unresolved', reason: 'missing' });
    expect(u.message.key).toBe('hardlink.recovery.unresolved');
    expect(u.reason?.key).toBe('hardlink.recovery.reason.missing');
    expect(recoveryRetryable({ kind: 'unresolved', reason: 'volumeUnavailable' })).toBe(true);
    expect(recoveryRetryable({ kind: 'unresolved', reason: 'missing' })).toBe(false);
    expect(recoveryRetryable({ kind: 'rolledBack' })).toBe(false);
  });
});

describe('display helpers', () => {
  it('computes the fraction of a stage by bytes, else by files', () => {
    const base = {
      stage: 'partial' as const,
      filesTotal: 10,
      filesDone: 5,
      bytesTotal: 0,
      bytesDone: 0,
    };
    expect(stageFraction(base)).toBe(0.5);
    expect(stageFraction({ ...base, bytesTotal: 100, bytesDone: 25 })).toBe(0.25);
    expect(stageFraction({ ...base, filesTotal: 0 })).toBe(0);
    expect(stageFraction({ ...base, filesTotal: 0, stage: 'done' })).toBe(1);
    expect(share(5, 0)).toBe(0);
    expect(share(5, 10)).toBe(0.5);
  });

  it('hints at other names, outside links, streams and review', () => {
    const f = {
      node: 1,
      path: 'p',
      otherPaths: ['q'],
      allocated: 1,
      freeable: 0,
      modified: null,
      linkCount: 2,
      streamCount: 1,
      verdict: 'review' as const,
    };
    expect(fileHints(f).map((m) => m.key)).toEqual([
      'duplicates.hint.otherNames',
      'duplicates.hint.streams',
      'duplicates.hint.review',
    ]);
    expect(fileHints({ ...f, otherPaths: [], streamCount: null, verdict: 'unclassified' })).toEqual(
      [{ key: 'duplicates.hint.linkedOutside', params: { count: 2 } }],
    );
  });

  it('applies detection events', () => {
    const s = { phase: 'running' as const, progress: null, summary: null, error: null } as {
      phase: 'running' | 'done' | 'cancelled' | 'failed';
      progress: unknown;
      summary: unknown;
      error: unknown;
    };
    const snap = {
      stage: 'full' as const,
      filesTotal: 2,
      filesDone: 1,
      bytesTotal: 0,
      bytesDone: 0,
    };
    applyDuplicateEvent(s as never, { kind: 'progress', progress: snap });
    expect(s.progress).toEqual(snap);
    const events: DuplicateEvent[] = [{ kind: 'cancelled' }];
    for (const e of events) applyDuplicateEvent(s as never, e);
    expect(s.phase).toBe('cancelled');
    // Late progress after the end is ignored.
    applyDuplicateEvent(s as never, { kind: 'progress', progress: { ...snap, filesDone: 2 } });
    expect(s.progress).toEqual(snap);
  });
});

async function detect(): Promise<void> {
  await new Promise<void>((resolve, reject) => {
    void mockApi
      .duplicatesStart(1, (e) => {
        if (e.kind === 'finished') resolve();
        if (e.kind === 'failed') reject(new Error('failed'));
      })
      .catch(reject);
  });
}

describe('opening the duplicates screen', () => {
  beforeEach(() => {
    resetMockDuplicates();
    duplicates.syncWith(null);
  });

  it('searches right away, once, and keeps an existing result', async () => {
    const start = vi.spyOn(mockApi, 'duplicatesStart');
    duplicates.ensureStarted(1);
    expect(duplicates.phase).toBe('running');
    duplicates.ensureStarted(1);
    await vi.waitFor(() => expect(duplicates.phase).toBe('done'), 10_000);
    const version = duplicates.version;
    duplicates.ensureStarted(1);
    expect(duplicates.phase).toBe('done');
    expect(duplicates.version).toBe(version);
    expect(start).toHaveBeenCalledTimes(1);
    start.mockRestore();
  });
});

describe('mock duplicates and hardlinks', () => {
  beforeEach(() => resetMockDuplicates());

  it('has no results before a detection', async () => {
    await expect(mockApi.duplicatesSummary(1)).rejects.toMatchObject({ code: 'duplicates.stale' });
  });

  it('detects, pages groups and lists the copies of a group', async () => {
    await detect();
    const s = await mockApi.duplicatesSummary(1);
    expect(s.groups).toBe(124);
    const first = await mockApi.duplicatesGroups(1, 0, 3);
    expect(first.total).toBe(124);
    expect(first.items.map((g) => g.index)).toEqual([0, 1, 2]);
    // Largest reclaimable first.
    expect(first.items[0]!.reclaimable).toBeGreaterThanOrEqual(first.items[1]!.reclaimable);
    const files = await mockApi.duplicatesGroupFiles(1, first.items[0]!.index, 0, 10);
    expect(files.items.length).toBe(first.items[0]!.copies);
    await expect(mockApi.duplicatesGroupFiles(1, 9999, 0, 10)).rejects.toMatchObject({
      code: 'duplicates.invalidGroup',
    });
  });

  it('plans one kept copy per group and honours manual picks', async () => {
    await detect();
    const oldest = await mockApi.duplicatesPlan(1, keepRequest('oldest', new Map()));
    expect(oldest.groups.length).toBe(124);
    for (const g of oldest.groups) {
      expect(g.remove.length).toBeGreaterThan(0);
      expect(g.remove).not.toContain(g.keep);
    }
    const idx = (await mockApi.duplicatesGroups(1, 0, 1)).items[0]!.index;
    const files = (await mockApi.duplicatesGroupFiles(1, idx, 0, 10)).items;
    const pick = files[0]!.node;
    const manual = await mockApi.duplicatesPlan(1, keepRequest('manual', new Map([[idx, pick]])));
    expect(manual.groups.map((g) => g.group)).toEqual([idx]);
    expect(manual.groups[0]!.keep).toBe(pick);
    expect(manual.skipped.length).toBe(123);
    expect(manual.skipped.every((s) => s.reason === 'noKeepChosen')).toBe(true);
  });

  it('refuses a batch that would remove every copy, for both actions', async () => {
    await detect();
    const idx = (await mockApi.duplicatesGroups(1, 0, 1)).items[0]!.index;
    const all = (await mockApi.duplicatesGroupFiles(1, idx, 0, 10)).items.map((f) => f.node);
    const bad = [{ group: idx, keep: all[0]!, remove: all }];
    await expect(mockApi.duplicatesRecyclePreview(1, bad)).rejects.toMatchObject({
      code: 'duplicates.allCopies',
    });
    await expect(mockApi.duplicatesHardlinkPreview(1, bad)).rejects.toMatchObject({
      code: 'duplicates.allCopies',
    });
    await expect(
      mockApi.duplicatesHardlinkPreview(1, [{ group: idx, keep: null, remove: all }]),
    ).rejects.toMatchObject({ code: 'duplicates.allCopies' });
    await expect(
      mockApi.duplicatesHardlinkPreview(1, [{ group: idx, keep: null, remove: [all[1]!] }]),
    ).rejects.toMatchObject({ code: 'duplicates.noKeep' });
  });

  it('previews a hardlink replacement with exclusions, executes it and pages the results', async () => {
    await detect();
    const plan = await mockApi.duplicatesPlan(1, keepRequest('oldest', new Map()));
    const h = await mockApi.duplicatesHardlinkPreview(1, picksFromPlan(plan));
    expect(h.summary.warnings.slice(0, 4)).toEqual([...REQUIRED_HARDLINK_WARNINGS]);
    // The ISO copy with an alternate stream and the hardlinked archive are excluded.
    const excluded = await mockApi.hardlinkPreviewExcluded(h.previewId, 0, 10);
    expect(excluded.items.map((x) => x.reason).sort()).toEqual(
      expect.arrayContaining(['alternateStreams']),
    );
    expect(h.summary.items).toBeGreaterThan(100);
    expect(h.summary.bulk?.expected).toBe(String(h.summary.items));
    await expect(mockApi.hardlinkExecute(h.previewId, null, () => {})).rejects.toMatchObject({
      code: 'actions.confirmationMismatch',
    });
    const events: string[] = [];
    await new Promise<void>((resolve) => {
      void mockApi.hardlinkExecute(h.previewId, h.summary.bulk!.expected, (e) => {
        events.push(e.kind);
        if (e.kind === 'finished') resolve();
      });
    });
    expect(events.at(-1)).toBe('finished');
    const skipped = await mockApi.hardlinkResultItems(h.previewId, 'skipped', 0, 50);
    expect(skipped.total).toBeGreaterThan(0);
    // A preview executes only once.
    await expect(
      mockApi.hardlinkExecute(h.previewId, h.summary.bulk!.expected, () => {}),
    ).rejects.toMatchObject({ code: 'actions.stale' });
  });

  it('previews a Recycle Bin removal through the existing action preview', async () => {
    await detect();
    const idx = (await mockApi.duplicatesGroups(1, 0, 1)).items[0]!.index;
    const files = (await mockApi.duplicatesGroupFiles(1, idx, 0, 10)).items.map((f) => f.node);
    const p = await mockApi.duplicatesRecyclePreview(1, [
      { group: idx, keep: files[0]!, remove: files.slice(1) },
    ]);
    expect(p.summary.items).toBe(files.length - 1);
  });
});
