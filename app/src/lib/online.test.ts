import { beforeEach, describe, expect, it } from 'vitest';
import en from './i18n/locales/en.json';
import type {
  DehydrationStatus,
  ExcludeReason,
  FollowUpProgress,
  OnlineOnlySummary,
  UnpinEvent,
} from './api';
import { actionMockControl } from './actions.mock';
import { mockApi } from './api.mock';
import { resetMockHistory } from './history.mock';
import type { SyncRootSummary } from './api';
import {
  ageChoices,
  canActOnRoot,
  canLaunchPinned,
  canLaunchRoot,
  canExecuteOnline,
  groupRoots,
  launchRoot,
  onlineActionOffered,
  pathInRoot,
  totalFreeable,
  canRepin,
  followUpHeadline,
  followUpStatusMessage,
  freedSoFar,
  onlineBlocked,
  onlineWarnings,
  repinStatusMessage,
} from './online';
import { codeMessage, warningMessage } from './preview';

const fmt = { number: String, bytes: (n: number) => `${n} B` };
const tally = (files: number) => ({ files, logical: files * 10, allocated: files * 10 });

const summary = (over: Partial<OnlineOnlySummary> = {}): OnlineOnlySummary => ({
  dryRun: false,
  allowPinned: false,
  files: 3,
  logical: 30,
  allocated: 30,
  expectedFreed: 30,
  alreadyUnpinned: tally(0),
  pinnedIncluded: tally(0),
  pinnedAvailable: tally(1),
  roots: [],
  merged: 0,
  excluded: 0,
  excludedByReason: [],
  leftBelow: [],
  warnings: [{ kind: 'dryRun' }, { kind: 'providerFreesLater' }],
  bulk: null,
  syncDiscoveryIncomplete: false,
  ...over,
});

const progress = (over: Partial<FollowUpProgress> = {}): FollowUpProgress => ({
  operation: 'op',
  rounds: 1,
  finished: false,
  stopped: false,
  total: { items: 2, allocated: 20 },
  freed: { items: 1, allocated: 10 },
  pending: { items: 1, allocated: 10 },
  awaitingProvider: 1,
  notInSync: 0,
  providerSchedule: 0,
  failed: { items: 0, allocated: 0 },
  freeBefore: 100,
  freeNow: 110,
  totalSeconds: 300,
  ...over,
});

describe('online-only preview', () => {
  it('can execute only with files, a matching typed count and complete discovery', () => {
    expect(canExecuteOnline(summary(), '')).toBe(true);
    expect(canExecuteOnline(summary({ files: 0 }), '')).toBe(false);
    const bulk = {
      files: 3,
      logical: 30,
      expected: '3',
      countThreshold: 1,
      bytesThreshold: 1,
      countExceeded: true,
      bytesExceeded: false,
    };
    expect(canExecuteOnline(summary({ bulk }), '')).toBe(false);
    expect(canExecuteOnline(summary({ bulk }), ' 3 ')).toBe(true);
    const blocked = summary({ syncDiscoveryIncomplete: true });
    expect(onlineBlocked(blocked)).toBe(true);
    expect(canExecuteOnline(blocked, '')).toBe(false);
    // A dry run may still run.
    expect(canExecuteOnline({ ...blocked, dryRun: true }, '')).toBe(true);
  });

  it('lists warnings except the dry-run banner, with texts', () => {
    const w = onlineWarnings(
      summary({
        warnings: [{ kind: 'dryRun' }, { kind: 'pinnedIncluded', items: 2, allocated: 5 }],
      }),
    );
    expect(w).toEqual([{ kind: 'pinnedIncluded', items: 2, allocated: 5 }]);
    const m = warningMessage(w[0], fmt);
    expect(m).toEqual({
      key: 'actions.warning.pinnedIncluded',
      params: { count: '2', size: '5 B' },
    });
    for (const kind of ['nothingToMakeOnlineOnly', 'providerFreesLater'] as const) {
      expect(warningMessage({ kind }, fmt).key in en).toBe(true);
    }
  });

  it('has a text for every exclude reason', () => {
    const reasons: ExcludeReason[] = [
      'notInSupportedSyncRoot',
      'unregisteredSyncFolder',
      'pinned',
      'cloudExcluded',
      'cloudNotInSync',
      'cloudStateUnknown',
      'alreadyOnlineOnly',
      'providerNotSupported',
      'providerManaged',
      'hardlinked',
      'noCandidates',
    ];
    for (const r of reasons)
      expect(codeMessage('actions.exclude', r).key).not.toBe('actions.unknownCode');
  });

  it('has a text for every refusal and skip code of online-only', () => {
    const codes = [
      'notPlaceholder',
      'stateUnknown',
      'notCloudReparse',
      'notInSync',
      'pinned',
      'parentPinned',
      'excluded',
      'pinInherited',
      'unknownPinState',
      'nothingToFree',
      'recallOnOpen',
      'nameNotSupported',
      'pinChanged',
      'cannotRestore',
      'osError',
      'volumeGone',
      'identityChanged',
      'pathChanged',
      'missing',
    ];
    for (const c of codes) expect(codeMessage('actions.skip', c).key).toBe(`actions.skip.${c}`);
  });
});

describe('follow-up', () => {
  it('describes every state', () => {
    const states: DehydrationStatus[] = [
      { status: 'freed' },
      { status: 'pending', reason: 'awaitingProvider' },
      { status: 'pending', reason: 'notInSync' },
      { status: 'pending', reason: 'providerSchedule' },
      { status: 'failed', reason: 'missing' },
      { status: 'failed', reason: 'identityChanged' },
      { status: 'failed', reason: 'notPlaceholder' },
      { status: 'failed', reason: 'pinChanged' },
      { status: 'failed', reason: 'checkFailed' },
    ];
    for (const s of states) expect(followUpStatusMessage(s).key in en).toBe(true);
  });

  it('reports the measured space and how it ended', () => {
    expect(freedSoFar(progress())).toBe(10);
    expect(freedSoFar(progress({ freeNow: null }))).toBeNull();
    expect(followUpHeadline(progress())).toBe('online.followUp.running');
    expect(followUpHeadline(progress({ finished: true, stopped: true }))).toBe(
      'online.followUp.stopped',
    );
    expect(followUpHeadline(progress({ finished: true }))).toBe('online.followUp.timeUp');
    expect(
      followUpHeadline(progress({ finished: true, pending: { items: 0, allocated: 0 } })),
    ).toBe('online.followUp.done');
    // Only files left to the provider's own schedule: not "time is up".
    expect(
      followUpHeadline(progress({ finished: true, awaitingProvider: 0, providerSchedule: 1 })),
    ).toBe('online.followUp.doneProvider');
  });

  it('words files that were already unpinned before', () => {
    const w = warningMessage(
      { kind: 'alreadyUnpinned', items: 2, allocated: 5 },
      {
        number: String,
        bytes: (n) => `${n} B`,
      },
    );
    expect(w).toEqual({
      key: 'actions.warning.alreadyUnpinned',
      params: { count: '2', size: '5 B' },
    });
    expect(w.key in en).toBe(true);
    expect('online.followUp.providerSchedule' in en).toBe(true);
    expect('online.result.unpinnedUnexpectedItem' in en).toBe(true);
  });
});

describe('mock flow', () => {
  beforeEach(() => {
    actionMockControl.dryRun = false;
    resetMockHistory();
  });

  it('includes pinned files only with the opt-in and follows a real run', async () => {
    const off = await mockApi.unpinPreview(1, { nodes: [30, 5], rules: [] }, false, null);
    expect(off.summary.files).toBe(2);
    expect(off.summary.pinnedAvailable.files).toBe(1);
    expect(off.summary.excluded).toBe(1);
    const on = await mockApi.unpinPreview(1, { nodes: [30], rules: [] }, true, null);
    expect(on.summary.files).toBe(3);
    expect(on.summary.pinnedIncluded.files).toBe(1);

    const events: UnpinEvent[] = [];
    await new Promise<void>((resolve) => {
      void mockApi.unpinExecute(off.previewId, null, (e) => {
        events.push(e);
        if (e.kind === 'followUp' && e.progress.finished) resolve();
      });
    });
    const finished = events.find((e) => e.kind === 'finished');
    expect(finished?.kind === 'finished' && finished.followed).toBe(true);
    const last = events[events.length - 1];
    expect(last.kind === 'followUp' && last.progress.freed.items).toBe(2);
    const rows = await mockApi.unpinFollowUpItems(off.previewId, 'freed', 0, 10);
    expect(rows.total).toBe(2);
    // A preview executes once.
    await expect(mockApi.unpinExecute(off.previewId, null, () => {})).rejects.toMatchObject({
      code: 'actions.stale',
    });
  });

  it('undoes an online-only operation from the history', async () => {
    const list = await mockApi.historyList(0, 50);
    const op = list.items.find((o) => o.kind === 'unpin');
    expect(op && canRepin(op)).toBe(true);
    expect(op?.repinDownloads.count).toBe(1);
    expect(op?.followUp?.freed.count).toBe(1);
    // Restoring "always keep on this device" needs the confirmation.
    await expect(mockApi.historyRepin(op!.id, null, false)).rejects.toMatchObject({
      code: 'history.confirmDownloads',
    });
    expect('error.history.confirmDownloads' in en).toBe(true);
    const r = await mockApi.historyRepin(op!.id, null, true);
    expect(r.items.map((i) => i.status.kind)).toEqual(['repinned', 'repinned']);
    expect(r.items.map((i) => i.downloads)).toEqual([false, true]);
    const after = (await mockApi.historyList(0, 50)).items.find((o) => o.id === op!.id);
    expect(after && canRepin(after)).toBe(false);
    expect(repinStatusMessage({ kind: 'refused', reason: 'pinChanged' }).key).toBe(
      'actions.skip.pinChanged',
    );
    expect(repinStatusMessage({ kind: 'failed', code: 5 }).params).toEqual({
      code: '0x00000005',
    });
  });
});

const t3 = (files: number, allocated = files * 10) => ({ files, logical: allocated, allocated });

function root(over: Partial<SyncRootSummary> = {}): SyncRootSummary {
  return {
    name: 'OneDrive',
    provider: 'OneDrive',
    path: 'C:\\Users\\Me\\OneDrive',
    registered: true,
    source: 'cloudFiles',
    service: 'oneDrive',
    onlineOnlySupported: true,
    appCanUnpin: true,
    advice: 'onlineOnlyHere',
    foundInScan: true,
    node: 30,
    tally: t3(10),
    cloud: {
      candidates: t3(8, 80),
      candidatesByAge: {
        overOneYear: t3(3, 30),
        over90Days: t3(2, 20),
        recent: t3(3, 30),
        unknown: t3(0),
      },
      pinned: t3(2, 20),
      onlineOnly: t3(5, 0),
      notInSync: t3(0),
      excluded: t3(0),
      unknown: t3(0),
      providerNotSupported: t3(0),
    },
    ...over,
  };
}

describe('proposal helpers', () => {
  it('offers the year and 90-day choices, the latter including the former', () => {
    const c = ageChoices(root());
    expect(c.map((x) => [x.days, x.tally.allocated])).toEqual([
      [365, 30],
      [90, 50],
    ]);
    const none = root();
    none.cloud.candidatesByAge.over90Days = t3(0);
    none.cloud.candidatesByAge.overOneYear = t3(0);
    expect(ageChoices(none)).toEqual([]);
  });

  it('groups sync folders and ignores those outside the scan', () => {
    const g = groupRoots([
      root(),
      root({
        name: 'Box',
        onlineOnlySupported: false,
        appCanUnpin: false,
        advice: 'useServiceSettings',
      }),
      root({ name: 'Dropbox', registered: false, advice: 'dropboxLegacy' }),
      root({ name: 'Elsewhere', foundInScan: false }),
    ]);
    expect(g.offered.map((r) => r.name)).toEqual(['OneDrive']);
    expect(g.infoOnly.map((r) => r.name)).toEqual(['Box']);
    expect(g.untouched.map((r) => r.name)).toEqual(['Dropbox']);
    expect(totalFreeable(g.offered)).toBe(80);
  });

  it('launches a root with the age and the pinned opt-in only when asked', () => {
    expect(launchRoot(root(), { minAgeDays: 365 })).toEqual({
      nodes: [30],
      minAgeDays: 365,
      allowPinned: false,
    });
    expect(launchRoot(root(), { allowPinned: true })?.allowPinned).toBe(true);
    expect(launchRoot(root())?.allowPinned).toBe(false);
    expect(launchRoot(root({ node: null }))).toBeNull();
    expect(canLaunchRoot(root({ node: null }))).toBe(false);
    expect(canLaunchPinned(root())).toBe(true);
  });

  it('decides when "Make online-only" is offered for picked paths', () => {
    const roots = [root(), root({ name: 'Dropbox', path: 'C:\\Dropbox', registered: false })];
    expect(pathInRoot('Users\\Me\\OneDrive\\Test\\a.txt', 'C:\\Users\\Me\\OneDrive')).toBe(true);
    expect(pathInRoot('C:\\users\\me\\onedrive', 'C:\\Users\\Me\\OneDrive')).toBe(true);
    expect(pathInRoot('Users\\Me\\OneDrive2\\a', 'C:\\Users\\Me\\OneDrive')).toBe(false);
    expect(onlineActionOffered(['Users\\Me\\OneDrive\\OpenDiskSaver-test'], roots)).toBe(true);
    expect(onlineActionOffered(['Users\\Me\\Documents'], roots)).toBe(false);
    expect(onlineActionOffered(['Dropbox\\x'], roots)).toBe(false);
    expect(onlineActionOffered([], roots)).toBe(false);
  });

  it('shows Dropbox sizes but offers no action for it (advice only)', () => {
    const dropbox = root({
      name: 'Dropbox',
      provider: 'Dropbox',
      service: 'dropbox',
      path: 'C:\\Users\\Me\\Dropbox',
      node: 40,
      appCanUnpin: false,
      advice: 'dropboxMenu',
    });
    const g = groupRoots([root(), dropbox]);
    expect(g.offered.map((r) => r.name)).toEqual(['OneDrive', 'Dropbox']);
    expect(totalFreeable(g.offered)).toBe(160);
    expect(ageChoices(dropbox).length).toBe(2);
    expect(canActOnRoot(dropbox)).toBe(false);
    expect(canLaunchRoot(dropbox)).toBe(false);
    expect(canLaunchPinned(dropbox)).toBe(false);
    expect(launchRoot(dropbox, { minAgeDays: 365 })).toBeNull();
    expect(onlineActionOffered(['Users\\Me\\Dropbox\\a.txt'], [root(), dropbox])).toBe(false);
    expect(
      onlineActionOffered(
        ['Users\\Me\\Dropbox\\a.txt', 'Users\\Me\\OneDrive\\b.txt'],
        [root(), dropbox],
      ),
    ).toBe(true);
    expect('verdicts.syncRoots.advice.dropboxMenu' in en).toBe(true);
  });

  it('the mock applies the age selection', async () => {
    const r = await mockApi.unpinPreview(1, { nodes: [30], rules: [] }, false, 365);
    expect(r.summary.files).toBe(1);
    expect(r.summary.pinnedAvailable.files).toBe(1);
    const p = await mockApi.unpinPreview(1, { nodes: [30], rules: [] }, true, 365);
    expect(p.summary.files).toBe(2);
  });
});
