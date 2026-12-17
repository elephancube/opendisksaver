import { beforeEach, describe, expect, it } from 'vitest';
import type { OperationSummary, RestoreReport } from './api';
import { mockApi } from './api.mock';
import {
  canHardlinkUndo,
  canUndo,
  endKey,
  failureMessage,
  hardlinkUndoStatusMessage,
  hardlinkUndoTally,
  hexCode,
  interruptedTotals,
  outcomeCounts,
  outcomeKey,
  permanentInMixed,
  reasonMessage,
  restoreStatusMessage,
  restoreTally,
} from './history';
import { resetMockHistory } from './history.mock';
import { translate } from './i18n/core';
import { startupNotice } from './stores/startup.svelte';

const zero = { count: 0, bytes: 0 };
const op = (over: Partial<OperationSummary> = {}): OperationSummary => ({
  id: 'op',
  kind: 'recycle',
  dryRun: false,
  started: 0,
  ended: 1,
  endStatus: 'completed',
  total: { count: 3, bytes: 30 },
  succeeded: { count: 2, bytes: 20 },
  simulated: zero,
  skipped: zero,
  failed: { count: 1, bytes: 10 },
  notRun: zero,
  pending: zero,
  restorable: 2,
  deletedPermanently: zero,
  deletedNotRecycled: zero,
  repinnable: 0,
  repinDownloads: zero,
  hardlinkUndoable: 0,
  followUp: null,
  ...over,
});

describe('failures and permanent deletions', () => {
  it('shows a short, path-free failure text with the code', () => {
    const m = failureMessage(0x80070020, 'inUse');
    expect(m.key).toBe('failure.inUse');
    expect(translate('en', m.key, m.params)).toContain('0x80070020');
    // Unknown or missing message: the code only.
    expect(failureMessage(5, 'something new').key).toBe('history.reason.failed');
    expect(failureMessage(5, null).key).toBe('history.reason.failed');
    expect(reasonMessage({ status: 'failed', code: 5, message: 'shellPathMismatch' })?.key).toBe(
      'failure.shellPathMismatch',
    );
  });
  it('flags items Windows deleted instead of recycling', () => {
    expect(
      reasonMessage({ status: 'succeeded', recycleId: null, deletedNotRecycled: true })?.key,
    ).toBe('history.reason.deletedNotRecycled');
    expect(reasonMessage({ status: 'succeeded', recycleId: 'x' })).toBeNull();
    expect(reasonMessage({ status: 'skipped', reason: 'identityChanged' })?.key).toBe(
      'actions.skip.identityChanged',
    );
    expect(reasonMessage({ status: 'skipped', reason: 'pathChanged' })?.key).toBe(
      'history.reason.pathChanged',
    );
  });
  it('explains hardlink safeguards and undo refusals', () => {
    expect(reasonMessage({ status: 'skipped', reason: 'contentDiffers' })?.key).toBe(
      'hardlink.refusal.contentDiffers',
    );
    expect(reasonMessage({ status: 'skipped', reason: 'linkedFileChanged' })?.key).toBe(
      'hardlink.undo.linkedFileChanged',
    );
    expect(reasonMessage({ status: 'failed', code: 5, message: 'hardlinkLinkFailed' })?.key).toBe(
      'failure.hardlinkLinkFailed',
    );
  });
  it('shows permanent deletions inside other operations', () => {
    const two = { count: 2, bytes: 20 };
    expect(permanentInMixed(op())).toBeNull();
    expect(permanentInMixed(op({ deletedPermanently: two }))).toEqual(two);
    expect(permanentInMixed(op({ kind: 'permanentDelete', deletedPermanently: two }))).toBeNull();
  });
});

describe('history formatting', () => {
  it('offers undo only for real operations with items in the Recycle Bin', () => {
    expect(canUndo(op())).toBe(true);
    expect(canUndo(op({ dryRun: true }))).toBe(false);
    expect(canUndo(op({ restorable: 0 }))).toBe(false);
    expect(canUndo(op({ kind: 'restore' }))).toBe(false);
  });

  it('names how an operation ended', () => {
    expect(endKey(op())).toBe('history.end.completed');
    expect(endKey(op({ endStatus: null, ended: null }))).toBe('history.end.unfinished');
  });

  it('lists non-zero outcome counts in order', () => {
    expect(outcomeCounts(op()).map((c) => c.kind)).toEqual(['succeeded', 'failed']);
  });

  it('maps outcomes and reasons to messages', () => {
    expect(outcomeKey(null)).toBe('history.outcome.pending');
    expect(outcomeKey({ status: 'simulated' })).toBe('history.outcome.simulated');
    expect(reasonMessage({ status: 'skipped', reason: 'conflict' })).toEqual({
      key: 'history.reason.conflict',
    });
    expect(reasonMessage({ status: 'skipped', reason: 'somethingNew' })).toEqual({
      key: 'history.reason.other',
      params: { code: 'somethingNew' },
    });
    expect(reasonMessage({ status: 'failed', code: 0x80070020 })).toEqual({
      key: 'history.reason.failed',
      params: { code: '0x80070020' },
    });
    expect(reasonMessage({ status: 'notRun', reason: 'aborted' })?.key).toBe(
      'history.reason.notRun.aborted',
    );
    expect(reasonMessage({ status: 'succeeded' })).toBeNull();
    expect(hexCode(5)).toBe('0x00000005');
  });

  it('summarizes an undo', () => {
    const report: RestoreReport = {
      restoreOperation: 'r',
      dryRun: false,
      journalError: false,
      items: [
        { index: 0, path: 'a', size: 1, status: { kind: 'restored' } },
        { index: 1, path: 'b', size: 1, status: { kind: 'conflict' } },
        { index: 2, path: 'c', size: 1, status: { kind: 'failed', code: 5 } },
      ],
    };
    expect(restoreTally(report)).toEqual({ total: 3, restored: 1, simulated: 0, problems: 2 });
    const m = restoreStatusMessage({ kind: 'failed', code: 5 });
    expect(translate('en', m.key, m.params)).toBe('Failed (error 0x00000005)');
    expect(restoreStatusMessage({ kind: 'notInRecycleBin' }).key).toBe(
      'history.restore.status.notInRecycleBin',
    );
  });

  it('totals the startup notice', () => {
    expect(interruptedTotals(null)).toEqual({ operations: 0, items: 0, bytes: 0 });
    const t = interruptedTotals({
      warningCount: 0,
      incomplete: [
        {
          id: 'a',
          kind: 'recycle',
          dryRun: false,
          started: 0,
          totalItems: 5,
          pendingItems: 2,
          pendingBytes: 20,
        },
        {
          id: 'b',
          kind: 'unpin',
          dryRun: true,
          started: 0,
          totalItems: 1,
          pendingItems: 1,
          pendingBytes: 5,
        },
      ],
    });
    expect(t).toEqual({ operations: 2, items: 3, bytes: 25 });
    expect(translate('en', 'startup.incomplete', { count: 3 })).toContain('3 items');
    expect(translate('ja', 'startup.incomplete', { count: 1 })).toContain('1件');
  });
});

describe('mock history', () => {
  beforeEach(() => resetMockHistory());

  it('undo restores items and records a restore operation', async () => {
    const before = await mockApi.historyList(0, 50);
    const recycle = before.items.find((o) => canUndo(o))!;
    const report = await mockApi.historyRestore(recycle.id, null);
    expect(report.items.map((i) => i.status.kind)).toEqual(['restored', 'restored', 'conflict']);
    const after = await mockApi.historyList(0, 50);
    expect(after.total).toBe(before.total + 1);
    expect(after.items[0]!.kind).toBe('restore');
    expect(after.items.find((o) => o.id === recycle.id)!.restorable).toBe(1);
  });

  it('dry-run operations offer no undo', async () => {
    const list = await mockApi.historyList(0, 50);
    const dry = list.items.find((o) => o.dryRun)!;
    expect(canUndo(dry)).toBe(false);
    const items = await mockApi.historyItems(dry.id, 0, 10);
    expect(items.items.every((i) => !i.restorable)).toBe(true);
  });

  it('the startup notice hides once acknowledged', async () => {
    await startupNotice.load();
    expect(startupNotice.visible).toBe(true);
    await startupNotice.acknowledge();
    expect(startupNotice.visible).toBe(false);
    await startupNotice.load();
    expect(startupNotice.visible).toBe(false);
  });

  it('unknown operations reject with a backend error', async () => {
    await expect(mockApi.historyItems('nope', 0, 10)).rejects.toMatchObject({
      code: 'history.unknownOperation',
    });
  });
});

describe('hardlink undo', () => {
  beforeEach(() => resetMockHistory());

  it('is offered for real operations with undoable items only', () => {
    expect(canHardlinkUndo(op({ hardlinkUndoable: 2 }))).toBe(true);
    expect(canHardlinkUndo(op({ hardlinkUndoable: 2, dryRun: true }))).toBe(false);
    expect(canHardlinkUndo(op({ hardlinkUndoable: 0 }))).toBe(false);
    // The Recycle Bin restore is not offered for it: the item needs the hardlink undo.
    expect(canUndo(op({ kind: 'hardlinkReplace', restorable: 0, hardlinkUndoable: 2 }))).toBe(
      false,
    );
  });

  it('explains statuses with the shared refusal texts', () => {
    expect(hardlinkUndoStatusMessage({ kind: 'undone' }).key).toBe(
      'history.hardlinkUndo.status.undone',
    );
    expect(hardlinkUndoStatusMessage({ kind: 'refused', reason: 'lastLink' }).key).toBe(
      'hardlink.undo.lastLink',
    );
    expect(hardlinkUndoStatusMessage({ kind: 'refused', reason: 'inUse' }).key).toBe(
      'hardlink.refusal.inUse',
    );
    expect(hardlinkUndoStatusMessage({ kind: 'refused', reason: 'x' }).params).toEqual({
      code: 'x',
    });
    expect(hardlinkUndoStatusMessage({ kind: 'failed', code: 5 }).params).toEqual({
      code: '0x00000005',
    });
  });

  it('mock undo makes replaced files independent and records an operation', async () => {
    const list = await mockApi.historyList(0, 50);
    const hl = list.items.find((o) => o.kind === 'hardlinkReplace')!;
    expect(hl.hardlinkUndoable).toBe(2);
    const items = await mockApi.historyItems(hl.id, 0, 10);
    expect(items.items.every((i) => i.hardlinkUndoable)).toBe(true);
    const report = await mockApi.historyHardlinkUndo(hl.id, null);
    expect(hardlinkUndoTally(report)).toEqual({ total: 2, undone: 2, simulated: 0, problems: 0 });
    const after = await mockApi.historyList(0, 50);
    expect(after.items.find((o) => o.id === hl.id)!.hardlinkUndoable).toBe(0);
    expect(after.items[0]!.kind).toBe('hardlinkUndo');
    const again = await mockApi.historyHardlinkUndo(hl.id, null);
    expect(again.items).toEqual([]);
  });

  it('mock recovery lists what was rolled back', async () => {
    const r = await mockApi.hardlinkRecover();
    expect(r[0]!.state.kind).toBe('rolledBack');
  });
});
