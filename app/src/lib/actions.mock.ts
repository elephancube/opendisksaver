import type {
  Api,
  ExecutionSummary,
  ItemResult,
  PreviewHandle,
  PreviewRow,
  PreviewSummary,
  Selection,
} from './api';

/** Browser mock of the Recycle Bin action: every selection becomes one recyclable item. */
type ActionsApi = Pick<
  Api,
  | 'actionPreview'
  | 'actionPreviewItems'
  | 'actionPreviewExcluded'
  | 'actionExecute'
  | 'actionCancel'
  | 'actionResultItems'
>;

const MB = 1024 ** 2;

interface MockPreview {
  rows: PreviewRow[];
  summary: PreviewSummary;
  results: ItemResult[] | null;
}

const previews = new Map<number, MockPreview>();
let nextId = 0;

function summaryOf(rows: PreviewRow[], excluded: number): PreviewSummary {
  const logical = rows.reduce((a, r) => a + r.logical, 0);
  const files = rows.reduce((a, r) => a + r.files, 0);
  return {
    dryRun: false,
    items: rows.length,
    files,
    dirs: rows.filter((r) => r.isDir).length,
    logical,
    allocated: logical,
    recyclableItems: rows.length,
    recyclableLogical: logical,
    freedWhenEmptied: logical,
    notRecyclableItems: 0,
    notRecyclableLogical: 0,
    freedIfDeletedPermanently: 0,
    notRecyclableByReason: [],
    merged: 0,
    excluded,
    excludedByReason: excluded > 0 ? [{ reason: 'needsManualSelection', items: excluded }] : [],
    volumes: [],
    warnings:
      rows.length > 0 ? [{ kind: 'recycleFreesAfterEmptying' }] : [{ kind: 'nothingToAct' }],
    bulk:
      files > 1000
        ? {
            expected: String(files),
            files,
            logical,
            countThreshold: 1000,
            bytesThreshold: 10 * 1024 ** 3,
            countExceeded: true,
            bytesExceeded: false,
          }
        : null,
    permanentDeleteOffered: false,
    hardlinkedItems: 0,
    manualReviewItems: 0,
  };
}

function page<T>(all: T[], offset: number, limit: number) {
  return { items: all.slice(offset, offset + limit), total: all.length, offset };
}

function stale() {
  return Promise.reject({ code: 'actions.stale', params: {} });
}

export const actionsMock: ActionsApi = {
  actionPreview(_scanId, selection: Selection) {
    const rows: PreviewRow[] = selection.nodes.map((node) => ({
      node,
      path: `C:\\Users\\Me\\item-${node}`,
      isDir: true,
      verdict: 'safeToDelete',
      logical: 10 * MB,
      allocated: 10 * MB,
      freed: 10 * MB,
      files: 3,
      recyclability: { kind: 'recyclable' },
      hardlinked: false,
    }));
    const id = ++nextId;
    const summary = summaryOf(rows, selection.rules.length);
    previews.set(id, { rows, summary, results: null });
    return Promise.resolve<PreviewHandle>({ previewId: id, summary: structuredClone(summary) });
  },
  actionPreviewItems(previewId, _filter, offset, limit) {
    const p = previews.get(previewId);
    return p ? Promise.resolve(page(p.rows, offset, limit)) : stale();
  },
  actionPreviewExcluded(previewId, offset) {
    return previews.has(previewId) ? Promise.resolve(page([], offset, 0)) : stale();
  },
  actionExecute(previewId, _typed, _permanent, onEvent) {
    const p = previews.get(previewId);
    if (!p || p.results) return stale();
    const results: ItemResult[] = p.rows.map((r) => ({
      node: r.node,
      path: r.path,
      isDir: r.isDir,
      action: 'recycle',
      outcome: { status: 'simulated' },
      journaled: true,
      logical: r.logical,
      freed: r.freed,
    }));
    p.results = results;
    const tally = (n: number) => ({ items: n, logical: n * 10 * MB, freed: n * 10 * MB });
    const summary: ExecutionSummary = {
      operation: null,
      dryRun: true,
      status: results.length > 0 ? 'completed' : 'nothingToDo',
      stop: null,
      succeeded: tally(0),
      deletedPermanently: tally(0),
      simulated: tally(results.length),
      skipped: tally(0),
      failed: tally(0),
      notRun: tally(0),
      skippedByReason: [],
      space: [],
      recycledNeedsEmptying: results.length > 0,
      journalComplete: true,
    };
    setTimeout(() => {
      onEvent({
        kind: 'progress',
        progress: {
          batch: 1,
          batches: 1,
          done: results.length,
          total: results.length,
          succeeded: 0,
          simulated: results.length,
          skipped: 0,
          failed: 0,
        },
      });
      onEvent({ kind: 'finished', summary });
    }, 0);
    return Promise.resolve();
  },
  actionCancel: () => Promise.resolve(),
  actionResultItems(previewId, _filter, offset, limit) {
    const p = previews.get(previewId);
    return p?.results ? Promise.resolve(page(p.results, offset, limit)) : stale();
  },
};
