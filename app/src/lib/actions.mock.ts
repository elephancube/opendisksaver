import type {
  Api,
  Excluded,
  ExecutionSummary,
  ItemResult,
  PreviewHandle,
  PreviewRow,
  PreviewSummary,
  Selection,
  VolumeBin,
} from './api';

/**
 * Browser mock of the Recycle Bin action with a realistic mix. Selecting by node id:
 * 2 is a protected system folder (excluded), 1 is an Unclassified folder (manual pick),
 * 12 is on a drive that has no Recycle Bin (offers permanent deletion), everything else
 * is recyclable. Every selected rule adds one 1,200-file item (so the bulk confirmation
 * shows up). Execution follows `actionMockControl.dryRun`.
 */
type ActionsApi = Pick<
  Api,
  | 'actionPreview'
  | 'actionPreviewItems'
  | 'actionPreviewExcluded'
  | 'actionExecute'
  | 'actionCancel'
  | 'actionResultItems'
>;

/** Test / mock hooks. */
export const actionMockControl = { dryRun: false };

const MB = 1024 ** 2;
const GB = 1024 ** 3;

interface MockPreview {
  rows: PreviewRow[];
  excluded: Excluded[];
  summary: PreviewSummary;
  results: ItemResult[] | null;
}

const previews = new Map<number, MockPreview>();
let nextId = 0;
let cancelled = false;

const binC: VolumeBin = {
  volume: 'c:',
  drive: 'fixed',
  volumeSize: 500 * GB,
  nukeOnDelete: false,
  capacity: 50 * GB,
  capacitySource: 'volume',
  used: 12 * GB,
  binDirLen: 40,
  mountPath: 'C:\\',
};
const binD: VolumeBin = {
  volume: 'd:',
  drive: 'removable',
  volumeSize: 64 * GB,
  nukeOnDelete: false,
  capacity: null,
  capacitySource: 'unknown',
  used: null,
  binDirLen: null,
  mountPath: 'D:\\',
};

function summaryOf(rows: PreviewRow[], excluded: Excluded[], dryRun: boolean): PreviewSummary {
  const sum = (f: (r: PreviewRow) => number, list = rows) => list.reduce((a, r) => a + f(r), 0);
  const bad = rows.filter((r) => r.recyclability.kind === 'notRecyclable');
  const good = rows.filter((r) => r.recyclability.kind === 'recyclable');
  const files = sum((r) => r.files);
  const logical = sum((r) => r.logical);
  const manual = rows.filter((r) => r.verdict === 'review' || r.verdict === 'unclassified');
  const hardlinked = rows.filter((r) => r.hardlinked).length;
  const reasons = new Map<string, number>();
  for (const x of excluded) reasons.set(x.reason, (reasons.get(x.reason) ?? 0) + 1);
  const warnings: PreviewSummary['warnings'] = [];
  if (dryRun) warnings.push({ kind: 'dryRun' });
  if (rows.length === 0) warnings.push({ kind: 'nothingToAct' });
  if (bad.length > 0) {
    warnings.push({
      kind: 'notRecyclable',
      items: bad.length,
      logical: sum((r) => r.logical, bad),
    });
    warnings.push({ kind: 'permanentDeleteIrreversible' });
  }
  if (hardlinked > 0) warnings.push({ kind: 'hardlinks', items: hardlinked });
  if (manual.length > 0) warnings.push({ kind: 'manualPicks', items: manual.length });
  if (good.length > 0) warnings.push({ kind: 'recycleFreesAfterEmptying' });
  const volumes: PreviewSummary['volumes'] = [];
  if (good.length > 0) {
    volumes.push({
      bin: binC,
      items: good.length,
      recyclableItems: good.length,
      recyclableBytes: sum((r) => r.logical, good),
      overflowItems: 0,
      overflowBytes: 0,
      otherItems: 0,
      otherBytes: 0,
      noBin: null,
    });
  }
  if (bad.length > 0) {
    volumes.push({
      bin: binD,
      items: bad.length,
      recyclableItems: 0,
      recyclableBytes: 0,
      overflowItems: 0,
      overflowBytes: 0,
      otherItems: bad.length,
      otherBytes: sum((r) => r.logical, bad),
      noBin: binD.drive === 'fixed' ? null : 'removable',
    });
  }
  return {
    dryRun,
    items: rows.length,
    files,
    dirs: rows.filter((r) => r.isDir).length,
    logical,
    allocated: sum((r) => r.allocated),
    recyclableItems: good.length,
    recyclableLogical: sum((r) => r.logical, good),
    freedWhenEmptied: sum((r) => r.freed, good),
    notRecyclableItems: bad.length,
    notRecyclableLogical: sum((r) => r.logical, bad),
    freedIfDeletedPermanently: sum((r) => r.freed, bad),
    notRecyclableByReason:
      bad.length > 0
        ? [{ reason: 'removable', items: bad.length, logical: sum((r) => r.logical, bad) }]
        : [],
    merged: 0,
    excluded: excluded.length,
    excludedByReason: [...reasons].map(([reason, items]) => ({
      reason: reason as Excluded['reason'],
      items,
    })),
    volumes,
    warnings,
    bulk:
      files > 1000
        ? {
            expected: String(files),
            files,
            logical,
            countThreshold: 1000,
            bytesThreshold: 10 * GB,
            countExceeded: true,
            bytesExceeded: false,
          }
        : null,
    permanentDeleteOffered: bad.length > 0,
    hardlinkedItems: hardlinked,
    manualReviewItems: manual.length,
    syncDiscoveryIncomplete: false,
  };
}

function page<T>(all: T[], offset: number, limit: number) {
  return { items: all.slice(offset, offset + limit), total: all.length, offset };
}

function stale() {
  return Promise.reject({ code: 'actions.stale', params: {} });
}

function rowOf(node: number): PreviewRow {
  const bad = node === 12;
  return {
    node,
    path: `${bad ? 'D:\\work' : 'C:\\Users\\Me'}\\item-${node}`,
    isDir: node !== 5,
    verdict: node === 1 ? 'unclassified' : 'safeToDelete',
    logical: 10 * MB,
    allocated: 12 * MB,
    freed: node === 7 ? 0 : 12 * MB,
    files: 3,
    recyclability: bad ? { kind: 'notRecyclable', reason: 'removable' } : { kind: 'recyclable' },
    hardlinked: node === 7,
  };
}

export const actionsMock: ActionsApi = {
  actionPreview(_scanId, selection: Selection) {
    const rows: PreviewRow[] = [];
    const excluded: Excluded[] = [];
    for (const node of selection.nodes) {
      if (node === 2) {
        excluded.push({
          node,
          path: 'C:\\Windows',
          reason: 'denied',
          deny: 'systemRoot',
          blocker: null,
        });
      } else rows.push(rowOf(node));
    }
    selection.rules.forEach((rule, i) => {
      rows.push({
        node: 1000 + i,
        path: `C:\\Users\\Me\\project-${i}\\node_modules`,
        isDir: true,
        verdict: 'safeToDelete',
        logical: 3 * GB,
        allocated: 3 * GB,
        freed: 3 * GB,
        files: 1200,
        recyclability: { kind: 'recyclable' },
        hardlinked: false,
      });
      void rule;
    });
    const id = ++nextId;
    const summary = summaryOf(rows, excluded, actionMockControl.dryRun);
    previews.set(id, { rows, excluded, summary, results: null });
    return Promise.resolve<PreviewHandle>({ previewId: id, summary: structuredClone(summary) });
  },
  actionPreviewItems(previewId, filter, offset, limit) {
    const p = previews.get(previewId);
    if (!p) return stale();
    const rows = p.rows.filter(
      (r) =>
        filter === 'all' || (filter === 'recyclable') === (r.recyclability.kind === 'recyclable'),
    );
    return Promise.resolve(page(rows, offset, limit));
  },
  actionPreviewExcluded(previewId, offset, limit) {
    const p = previews.get(previewId);
    return p ? Promise.resolve(page(p.excluded, offset, limit)) : stale();
  },
  actionExecute(previewId, typed, permanent, onEvent) {
    const p = previews.get(previewId);
    if (!p || p.results) return stale();
    if (p.summary.bulk && typed !== p.summary.bulk.expected) {
      return Promise.reject({ code: 'actions.confirmationMismatch', params: {} });
    }
    const dryRun = p.summary.dryRun;
    cancelled = false;
    const results: ItemResult[] = p.rows.map((r) => {
      const bad = r.recyclability.kind === 'notRecyclable';
      return {
        node: r.node,
        path: r.path,
        isDir: r.isDir,
        action: bad && permanent ? 'permanentDelete' : 'recycle',
        outcome:
          bad && !permanent
            ? { status: 'skipped', reason: 'notRecyclable' }
            : dryRun
              ? { status: 'simulated' }
              : { status: 'succeeded', recycleId: bad ? null : `$R${r.node}` },
        journaled: !(bad && !permanent),
        logical: r.logical,
        freed: r.freed,
      };
    });
    p.results = results;
    const sel = (status: string) => results.filter((r) => r.outcome.status === status);
    const tally = (list: ItemResult[]) => ({
      items: list.length,
      logical: list.reduce((a, r) => a + r.logical, 0),
      freed: list.reduce((a, r) => a + r.freed, 0),
    });
    const skipped = sel('skipped');
    const summary: ExecutionSummary = {
      action:
        permanent && results.every((r) => r.action === 'permanentDelete')
          ? 'permanentDelete'
          : 'recycle',
      operation: dryRun ? null : 'mock-op-1',
      dryRun,
      status: results.length > 0 ? 'completed' : 'nothingToDo',
      stop: null,
      succeeded: tally(sel('succeeded')),
      deletedPermanently: tally(results.filter((r) => r.action === 'permanentDelete')),
      deletedNotRecycled: tally([]),
      simulated: tally(sel('simulated')),
      skipped: tally(skipped),
      failed: tally([]),
      notRun: tally([]),
      skippedByReason:
        skipped.length > 0
          ? [
              {
                reason: 'notRecyclable',
                items: skipped.length,
                logical: skipped.reduce((a, r) => a + r.logical, 0),
              },
            ]
          : [],
      space: dryRun
        ? []
        : [
            { volume: 'c:', mountPath: 'C:\\', before: 40 * GB, after: 40 * GB },
            { volume: 'd:', mountPath: 'D:\\', before: null, after: null },
          ],
      recycledNeedsEmptying: results.some((r) => r.action === 'recycle'),
      journalComplete: true,
    };
    const batches = 3;
    const total = results.length;
    let batch = 0;
    const tick = () => {
      batch++;
      const done = cancelled ? total : Math.ceil((total * batch) / batches);
      onEvent({
        kind: 'progress',
        progress: {
          batch,
          batches,
          done,
          total,
          succeeded: dryRun ? 0 : done,
          simulated: dryRun ? done : 0,
          skipped: 0,
          failed: 0,
        },
      });
      if (batch >= batches || cancelled) onEvent({ kind: 'finished', summary });
      else setTimeout(tick, 400);
    };
    setTimeout(tick, 0);
    return Promise.resolve();
  },
  actionCancel() {
    cancelled = true;
    return Promise.resolve();
  },
  actionResultItems(previewId, filter, offset, limit) {
    const p = previews.get(previewId);
    if (!p?.results) return stale();
    const rows = p.results.filter((r) => filter === 'all' || r.outcome.status === filter);
    return Promise.resolve(page(rows, offset, limit));
  },
};
