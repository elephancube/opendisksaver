import type {
  Api,
  Excluded,
  ExecutionSummary,
  FollowUpProgress,
  FollowUpRow,
  ItemResult,
  OnlineOnlyRow,
  OnlineOnlySummary,
  UnpinPreviewHandle,
} from './api';
import { actionMockControl } from './actions.mock';

/**
 * Browser mock of "make online-only": node 30 is the mock OneDrive folder (three local files,
 * one of them pinned), any other node is outside a supported sync folder (excluded).
 * Execution follows `actionMockControl.dryRun`; a real run is followed by two follow-up
 * rounds (one file freed, then the second one; the pinned one stays pending if included).
 */
type OnlineApi = Pick<
  Api,
  | 'unpinPreview'
  | 'unpinPreviewItems'
  | 'unpinPreviewExcluded'
  | 'unpinExecute'
  | 'unpinCancel'
  | 'unpinResultItems'
  | 'unpinFollowUpItems'
  | 'unpinFollowUpCancel'
>;

const MB = 1024 ** 2;
const GB = 1024 ** 3;
const ROOT = 30;

interface MockPreview {
  rows: OnlineOnlyRow[];
  excluded: Excluded[];
  summary: OnlineOnlySummary;
  results: ItemResult[] | null;
  followUp: FollowUpRow[];
  stopFollowUp: boolean;
}

const previews = new Map<number, MockPreview>();
let nextId = 0;

const FILES: OnlineOnlyRow[] = [
  {
    node: 31,
    path: 'C:\\Users\\Me\\OneDrive\\Videos\\trip.mp4',
    logical: 900 * MB,
    allocated: 900 * MB,
    pinned: false,
    root: 'OneDrive - Personal',
  },
  {
    node: 32,
    path: 'C:\\Users\\Me\\OneDrive\\Archive\\2019.zip',
    logical: 1.2 * GB,
    allocated: 1.2 * GB,
    pinned: false,
    root: 'OneDrive - Personal',
  },
  {
    node: 33,
    path: 'C:\\Users\\Me\\OneDrive\\Photos\\raw.zip',
    logical: 2 * GB,
    allocated: 2 * GB,
    pinned: true,
    root: 'OneDrive - Personal',
  },
];

/** Days since each mock file was last used. */
const AGE_DAYS = new Map<number, number>([
  [31, 40],
  [32, 800],
  [33, 500],
]);

function page<T>(all: T[], offset: number, limit: number) {
  return { items: all.slice(offset, offset + limit), total: all.length, offset };
}

function stale() {
  return Promise.reject({ code: 'actions.stale', params: {} });
}

const tally = (rows: OnlineOnlyRow[]) => ({
  files: rows.length,
  logical: rows.reduce((a, r) => a + r.logical, 0),
  allocated: rows.reduce((a, r) => a + r.allocated, 0),
});

function summaryOf(
  rows: OnlineOnlyRow[],
  excluded: Excluded[],
  allowPinned: boolean,
  pinnedAvailable: OnlineOnlyRow[],
): OnlineOnlySummary {
  const all = tally(rows);
  const pinned = tally(rows.filter((r) => r.pinned));
  const dryRun = actionMockControl.dryRun;
  const warnings: OnlineOnlySummary['warnings'] = [];
  if (dryRun) warnings.push({ kind: 'dryRun' });
  if (rows.length === 0) warnings.push({ kind: 'nothingToMakeOnlineOnly' });
  else warnings.push({ kind: 'providerFreesLater' });
  if (pinned.files > 0)
    warnings.push({ kind: 'pinnedIncluded', items: pinned.files, allocated: pinned.allocated });
  const reasons = new Map<Excluded['reason'], number>();
  for (const x of excluded) reasons.set(x.reason, (reasons.get(x.reason) ?? 0) + 1);
  return {
    dryRun,
    allowPinned,
    files: all.files,
    logical: all.logical,
    allocated: all.allocated,
    expectedFreed: all.allocated,
    alreadyUnpinned: tally([]),
    pinnedIncluded: pinned,
    pinnedAvailable: tally(pinnedAvailable),
    roots:
      rows.length > 0
        ? [
            {
              name: 'OneDrive - Personal',
              path: 'C:\\Users\\Me\\OneDrive',
              service: 'oneDrive',
              tally: all,
              pinned,
            },
          ]
        : [],
    merged: 0,
    excluded: excluded.length,
    excludedByReason: [...reasons].map(([reason, items]) => ({ reason, items })),
    leftBelow:
      rows.length > 0
        ? [
            { reason: 'alreadyOnlineOnly', items: 9000 },
            { reason: 'cloudNotInSync', items: 3 },
          ]
        : [],
    warnings,
    bulk: null,
    syncDiscoveryIncomplete: false,
  };
}

function progressOf(p: MockPreview, finished: boolean): FollowUpProgress {
  const sum = (rows: FollowUpRow[]) => ({
    items: rows.length,
    allocated: rows.reduce((a, r) => a + r.allocated, 0),
  });
  const of = (s: string) => p.followUp.filter((r) => r.status.status === s);
  const freed = sum(of('freed'));
  return {
    operation: 'mock-unpin',
    rounds: 1,
    finished,
    stopped: p.stopFollowUp,
    total: sum(p.followUp),
    freed,
    pending: sum(of('pending')),
    awaitingProvider: of('pending').length,
    notInSync: 0,
    providerSchedule: 0,
    failed: sum(of('failed')),
    freeBefore: 40 * GB,
    freeNow: 40 * GB + freed.allocated,
    totalSeconds: 300,
  };
}

export const onlineMock: OnlineApi = {
  unpinPreview(_scanId, selection, allowPinned, minAgeDays) {
    const excluded: Excluded[] = [];
    let rows: OnlineOnlyRow[] = [];
    let pinnedAvailable: OnlineOnlyRow[] = [];
    for (const node of selection.nodes) {
      if (node === ROOT) {
        const old = FILES.filter(
          (f) => minAgeDays === null || (AGE_DAYS.get(f.node) ?? 0) >= minAgeDays,
        );
        rows = old.filter((f) => allowPinned || !f.pinned);
        pinnedAvailable = allowPinned ? [] : old.filter((f) => f.pinned);
      } else {
        excluded.push({
          node,
          path: `#${node}`,
          reason: 'notInSupportedSyncRoot',
          deny: null,
          blocker: null,
        });
      }
    }
    const id = ++nextId;
    const summary = summaryOf(rows, excluded, allowPinned, pinnedAvailable);
    previews.set(id, { rows, excluded, summary, results: null, followUp: [], stopFollowUp: false });
    return Promise.resolve<UnpinPreviewHandle>({
      previewId: id,
      summary: structuredClone(summary),
    });
  },
  unpinPreviewItems(previewId, offset, limit) {
    const p = previews.get(previewId);
    return p ? Promise.resolve(page(p.rows, offset, limit)) : stale();
  },
  unpinPreviewExcluded(previewId, offset, limit) {
    const p = previews.get(previewId);
    return p ? Promise.resolve(page(p.excluded, offset, limit)) : stale();
  },
  unpinExecute(previewId, _typed, onEvent) {
    const p = previews.get(previewId);
    if (!p || p.results) return stale();
    const dryRun = p.summary.dryRun;
    const results: ItemResult[] = p.rows.map((r) => ({
      node: r.node,
      path: r.path,
      isDir: false,
      action: 'unpin',
      outcome: dryRun
        ? { status: 'simulated' }
        : {
            status: 'succeeded',
            unpin: {
              previous: r.pinned ? 'pinned' : 'unspecified',
              fsId: null,
              volumeSerial: 1,
              method: 'pinState',
            },
          },
      journaled: true,
      logical: r.logical,
      freed: r.allocated,
    }));
    p.results = results;
    const t = (list: ItemResult[]) => ({
      items: list.length,
      logical: list.reduce((a, r) => a + r.logical, 0),
      freed: list.reduce((a, r) => a + r.freed, 0),
    });
    const none = t([]);
    const summary: ExecutionSummary = {
      action: 'unpin',
      operation: dryRun ? null : 'mock-unpin',
      dryRun,
      status: results.length > 0 ? 'completed' : 'nothingToDo',
      stop: null,
      succeeded: dryRun ? none : t(results),
      deletedPermanently: none,
      deletedNotRecycled: none,
      simulated: dryRun ? t(results) : none,
      skipped: none,
      failed: none,
      notRun: none,
      skippedByReason: [],
      space: [{ volume: 'c:', mountPath: 'C:\\', before: 40 * GB, after: 40 * GB }],
      recycledNeedsEmptying: false,
      journalComplete: true,
    };
    const followed = !dryRun && results.length > 0;
    p.followUp = p.rows.map((r, index) => ({
      index,
      node: r.node,
      path: r.path,
      allocated: r.allocated,
      status: { status: 'pending', reason: 'awaitingProvider' },
    }));
    const total = results.length;
    setTimeout(() => {
      onEvent({
        kind: 'progress',
        progress: {
          batch: 1,
          batches: 1,
          done: total,
          total,
          succeeded: dryRun ? 0 : total,
          simulated: dryRun ? total : 0,
          skipped: 0,
          failed: 0,
        },
      });
      onEvent({ kind: 'finished', summary, followed });
      if (!followed) return;
      // Round 1: the unpinned (not pinned before) files are freed; round 2: the rest stays.
      setTimeout(() => {
        if (p.stopFollowUp) {
          onEvent({ kind: 'followUp', progress: progressOf(p, true) });
          return;
        }
        p.followUp = p.followUp.map((r, i) =>
          p.rows[i].pinned ? r : { ...r, status: { status: 'freed' } },
        );
        onEvent({ kind: 'followUp', progress: progressOf(p, false) });
        setTimeout(() => onEvent({ kind: 'followUp', progress: progressOf(p, true) }), 800);
      }, 800);
    }, 0);
    return Promise.resolve();
  },
  unpinCancel: () => Promise.resolve(),
  unpinResultItems(previewId, filter, offset, limit) {
    const p = previews.get(previewId);
    if (!p?.results) return stale();
    const rows = p.results.filter((r) => filter === 'all' || r.outcome.status === filter);
    return Promise.resolve(page(rows, offset, limit));
  },
  unpinFollowUpItems(previewId, filter, offset, limit) {
    const p = previews.get(previewId);
    if (!p?.results) return stale();
    const rows = p.followUp.filter((r) => filter === 'all' || r.status.status === filter);
    return Promise.resolve(page(rows, offset, limit));
  },
  unpinFollowUpCancel(previewId) {
    const p = previews.get(previewId);
    if (p) p.stopFollowUp = true;
    return Promise.resolve();
  },
};
