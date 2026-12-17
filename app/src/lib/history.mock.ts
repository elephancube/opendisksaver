import type {
  Api,
  HardlinkUndoItem,
  HardlinkUndoReport,
  HistoryItemRow,
  OperationSummary,
  Outcome,
  RepinItemResult,
  RepinReport,
  RestoreItemResult,
  RestoreReport,
  StartupReport,
} from './api';

/** Sample journal for the browser mock: a real recycle, a dry run and an interrupted run. */
type HistoryApi = Pick<
  Api,
  | 'historyStartupReport'
  | 'historyAcknowledge'
  | 'historyList'
  | 'historyItems'
  | 'historyExportCsv'
  | 'historyRestore'
  | 'historyRepin'
  | 'historyHardlinkUndo'
  | 'hardlinkRecover'
>;

const MB = 1024 ** 2;
const DAY = 24 * 60 * 60 * 1000;
const now = Date.UTC(2026, 11, 17, 9, 30);

type MockItem = HistoryItemRow;

interface MockOp {
  summary: Omit<
    OperationSummary,
    | 'total'
    | 'succeeded'
    | 'simulated'
    | 'skipped'
    | 'failed'
    | 'notRun'
    | 'pending'
    | 'restorable'
    | 'deletedPermanently'
    | 'deletedNotRecycled'
    | 'repinnable'
    | 'repinDownloads'
    | 'hardlinkUndoable'
    | 'followUp'
  >;
  items: MockItem[];
}

const item = (
  index: number,
  path: string,
  size: number,
  outcome: Outcome | null,
  action: HistoryItemRow['action'] = 'recycle',
): MockItem => {
  const recycled = outcome?.status === 'succeeded' && !!outcome.recycleId;
  return {
    index,
    action,
    path,
    size,
    outcome,
    restorable: recycled && action === 'recycle',
    undoUnsupported: recycled && action !== 'recycle' && action !== 'hardlinkReplace',
    hardlinkUndoable: recycled && action === 'hardlinkReplace',
    repinnable: outcome?.status === 'succeeded' && !!outcome.unpin,
    previousPin: outcome?.status === 'succeeded' ? (outcome.unpin?.previous ?? null) : null,
    followUp: null,
  };
};

let ops: MockOp[] = [];
let startup: StartupReport = { incomplete: [], warningCount: 0 };
let nextOp = 5;

const unpinned = (previous: 'unspecified' | 'pinned'): Outcome => ({
  status: 'succeeded',
  unpin: {
    previous,
    fsId: '0000000000000000000000000000abcd',
    volumeSerial: 1,
    method: 'pinState',
  },
});

function reset() {
  const ok = (n: number): Outcome => ({ status: 'succeeded', recycleId: `mock-bin:${n}` });
  ops = [
    {
      summary: {
        id: 'mock-3',
        kind: 'recycle',
        dryRun: false,
        started: now - 2 * 60 * 60 * 1000,
        ended: now - 2 * 60 * 60 * 1000 + 4000,
        endStatus: 'completed',
      },
      items: [
        item(0, 'C:\\Users\\Me\\AppData\\Local\\Temp\\setup-log.txt', 2 * MB, ok(1)),
        item(1, 'C:\\Users\\Me\\Projects\\old-app\\node_modules', 340 * MB, ok(2)),
        item(2, 'C:\\Users\\Me\\Downloads\\installer.exe', 85 * MB, ok(3)),
        item(3, 'C:\\Users\\Me\\AppData\\Local\\Temp\\locked.tmp', 1 * MB, {
          status: 'failed',
          code: 0x80070020,
          message: 'inUse',
        }),
        item(4, 'C:\\Users\\Me\\Projects\\old-app\\dist', 12 * MB, {
          status: 'skipped',
          reason: 'changedSinceScan',
        }),
        item(5, 'C:\\Users\\Me\\Projects\\old-app\\coverage', 3 * MB, {
          status: 'succeeded',
          recycleId: null,
          deletedNotRecycled: true,
        }),
      ],
    },
    {
      summary: {
        id: 'mock-4',
        kind: 'hardlinkReplace',
        dryRun: false,
        started: now - 30 * 60 * 1000,
        ended: now - 30 * 60 * 1000 + 3000,
        endStatus: 'completed',
      },
      items: [
        item(0, 'D:\\Backup\\2024\\holiday.mp4', 640 * MB, ok(5), 'hardlinkReplace'),
        item(1, 'D:\\Backup\\2024\\holiday-copy.mp4', 640 * MB, ok(6), 'hardlinkReplace'),
      ],
    },
    {
      summary: {
        id: 'mock-2',
        kind: 'recycle',
        dryRun: true,
        started: now - DAY,
        ended: now - DAY + 1500,
        endStatus: 'completed',
      },
      items: [
        item(0, 'C:\\Users\\Me\\AppData\\Local\\Microsoft\\Edge\\Cache', 420 * MB, {
          status: 'simulated',
        }),
        item(1, 'C:\\Users\\Me\\AppData\\Local\\pip\\cache', 150 * MB, { status: 'simulated' }),
      ],
    },
    {
      summary: {
        id: 'mock-1',
        kind: 'recycle',
        dryRun: false,
        started: now - 3 * DAY,
        ended: null,
        endStatus: null,
      },
      items: [
        item(0, 'D:\\Build\\obj', 64 * MB, ok(4)),
        item(1, 'D:\\Build\\bin', 128 * MB, null),
        item(2, 'D:\\Build\\packages', 256 * MB, null),
      ],
    },
    {
      summary: {
        id: 'mock-0',
        kind: 'unpin',
        dryRun: false,
        started: now - 5 * DAY,
        ended: now - 5 * DAY + 2000,
        endStatus: 'completed',
      },
      items: [
        {
          ...item(
            0,
            'C:\\Users\\Me\\OneDrive\\Videos\\trip.mp4',
            900 * MB,
            unpinned('unspecified'),
            'unpin',
          ),
          followUp: { status: 'freed' },
        },
        {
          ...item(
            1,
            'C:\\Users\\Me\\OneDrive\\Photos\\2019.zip',
            300 * MB,
            unpinned('pinned'),
            'unpin',
          ),
          followUp: { status: 'pending', reason: 'awaitingProvider' },
        },
      ],
    },
  ];
  startup = {
    incomplete: [
      {
        id: 'mock-1',
        kind: 'recycle',
        dryRun: false,
        started: now - 3 * DAY,
        totalItems: 3,
        pendingItems: 2,
        pendingBytes: 384 * MB,
      },
    ],
    warningCount: 0,
  };
  nextOp = 5;
}
reset();

/** Test hook: restores the sample journal. */
export function resetMockHistory(): void {
  reset();
}

function summarize(op: MockOp): OperationSummary {
  const zero = () => ({ count: 0, bytes: 0 });
  const s: OperationSummary = {
    ...op.summary,
    total: zero(),
    succeeded: zero(),
    simulated: zero(),
    skipped: zero(),
    failed: zero(),
    notRun: zero(),
    pending: zero(),
    restorable: 0,
    deletedPermanently: zero(),
    deletedNotRecycled: zero(),
    repinnable: 0,
    repinDownloads: zero(),
    hardlinkUndoable: 0,
    followUp: null,
  };
  for (const it of op.items) {
    const add = (t: { count: number; bytes: number }) => {
      t.count++;
      t.bytes += it.size;
    };
    add(s.total);
    add(it.outcome ? s[it.outcome.status] : s.pending);
    if (it.restorable) s.restorable++;
    if (it.hardlinkUndoable) s.hardlinkUndoable++;
    if (it.repinnable) {
      s.repinnable++;
      if (it.previousPin === 'pinned') add(s.repinDownloads);
    }
    if (it.followUp) {
      s.followUp ??= { freed: zero(), pending: zero(), failed: zero() };
      add(s.followUp[it.followUp.status]);
    }
    if (it.outcome?.status === 'succeeded') {
      const dnr = it.outcome.deletedNotRecycled === true;
      if (dnr) add(s.deletedNotRecycled);
      if (dnr || it.action === 'permanentDelete') add(s.deletedPermanently);
    }
  }
  return s;
}

const page = <T>(all: T[], offset: number, limit: number) => ({
  items: all.slice(offset, offset + limit),
  total: all.length,
  offset,
});

const findOp = (id: string) => {
  const op = ops.find((o) => o.summary.id === id);
  return op
    ? Promise.resolve(op)
    : Promise.reject({ code: 'history.unknownOperation', params: {} });
};

/** Mock undo of "make online-only": every repinnable item is pinned again. */
function repinMock(
  op: MockOp,
  itemIds: number[] | null,
  confirmDownloads: boolean,
): Promise<RepinReport> {
  const wanted = op.items.filter((it) => (itemIds ? itemIds.includes(it.index) : it.repinnable));
  if (!confirmDownloads && wanted.some((it) => it.repinnable && it.previousPin === 'pinned'))
    return Promise.reject({ code: 'history.confirmDownloads', params: {} });
  const items: RepinItemResult[] = wanted.map((it) => {
    const status: RepinItemResult['status'] = it.repinnable
      ? { kind: 'repinned' }
      : { kind: 'notRepinnable' };
    const downloads = it.repinnable && it.previousPin === 'pinned';
    it.repinnable = false;
    return { index: it.index, path: it.path, size: it.size, downloads, status };
  });
  const id = items.some((r) => r.status.kind === 'repinned') ? `mock-${nextOp++}` : null;
  return Promise.resolve({ repinOperation: id, dryRun: false, items, journalError: false });
}

/** Mock undo of hardlink replacement: every undoable item becomes independent again. */
function hardlinkUndoMock(op: MockOp, itemIds: number[] | null): HardlinkUndoReport {
  const wanted = op.items.filter((it) =>
    itemIds ? itemIds.includes(it.index) : it.hardlinkUndoable,
  );
  const items: HardlinkUndoItem[] = wanted.map((it) => {
    const status: HardlinkUndoItem['status'] = it.hardlinkUndoable
      ? it.path.endsWith('-copy.mp4') && itemIds !== null
        ? { kind: 'refused', reason: 'linkedFileChanged' }
        : { kind: 'undone' }
      : { kind: 'notUndoable' };
    if (status.kind === 'undone') it.hardlinkUndoable = false;
    return { index: it.index, path: it.path, size: it.size, status };
  });
  const done = items.some((r) => r.status.kind === 'undone');
  let undoOperation: string | null = null;
  if (done) {
    undoOperation = `mock-${nextOp++}`;
    ops.unshift({
      summary: {
        id: undoOperation,
        kind: 'hardlinkUndo',
        dryRun: false,
        started: Date.now(),
        ended: Date.now(),
        endStatus: 'completed',
      },
      items: items
        .filter((r) => r.status.kind === 'undone')
        .map((r, n) => item(n, r.path, r.size, { status: 'succeeded' }, 'hardlinkUndo')),
    });
  }
  return { undoOperation, dryRun: false, items, journalError: false };
}

export const historyMock: HistoryApi = {
  historyHardlinkUndo: (opId, itemIds) => findOp(opId).then((op) => hardlinkUndoMock(op, itemIds)),
  hardlinkRecover: () =>
    Promise.resolve([
      {
        op: 'mock-0',
        index: 0,
        action: 'hardlinkReplace' as const,
        path: 'D:\\Backup\\2024\\holiday.mp4',
        tempPath: 'D:\\Backup\\2024\\holiday.mp4.ods-0.tmp',
        state: { kind: 'rolledBack' as const },
        journaled: true,
      },
      {
        op: 'mock-0',
        index: 1,
        action: 'hardlinkReplace' as const,
        path: 'D:\\Backup\\2024\\beach.mp4',
        tempPath: 'D:\\Backup\\2024\\beach.mp4.ods-1.tmp',
        state: { kind: 'unresolved' as const, reason: 'volumeUnavailable' },
        journaled: true,
      },
    ]),
  historyStartupReport: () => Promise.resolve(structuredClone(startup)),
  historyAcknowledge(ids) {
    startup = { ...startup, incomplete: startup.incomplete.filter((o) => !ids.includes(o.id)) };
    return Promise.resolve();
  },
  historyList: (offset, limit) =>
    Promise.resolve(
      page(
        ops.map((o) => summarize(o)),
        offset,
        limit,
      ),
    ),
  historyItems: (opId, offset, limit) =>
    findOp(opId).then((op) =>
      page(
        op.items.map((row) => structuredClone(row)),
        offset,
        limit,
      ),
    ),
  historyExportCsv: (opId) =>
    Promise.resolve(
      `C:\\Users\\Me\\Downloads\\OpenDiskSaver-history-20261217T093000Z${opId ? '-1' : ''}.csv`,
    ),
  historyRepin: (opId, itemIds, confirmDownloads) =>
    findOp(opId).then((op) => repinMock(op, itemIds, confirmDownloads)),
  historyRestore: (opId, itemIds) =>
    findOp(opId).then((op): RestoreReport => {
      const wanted = op.items.filter((it) =>
        itemIds ? itemIds.includes(it.index) : it.restorable,
      );
      const results: RestoreItemResult[] = wanted.map((it) => {
        // The installer path shows the "already exists" case; everything else comes back.
        const status: RestoreItemResult['status'] = !it.restorable
          ? { kind: it.undoUnsupported ? 'notSupported' : 'notRestorable' }
          : it.path.endsWith('installer.exe')
            ? { kind: 'conflict' }
            : { kind: 'restored' };
        if (status.kind === 'restored') it.restorable = false;
        return { index: it.index, path: it.path, size: it.size, status };
      });
      const attempted = results.some(
        (r) => r.status.kind === 'restored' || r.status.kind === 'conflict',
      );
      if (!attempted) {
        return { restoreOperation: null, dryRun: false, items: results, journalError: false };
      }
      const id = `mock-${nextOp++}`;
      ops.unshift({
        summary: {
          id,
          kind: 'restore',
          dryRun: false,
          started: Date.now(),
          ended: Date.now(),
          endStatus: 'completed',
        },
        items: results
          .filter((r) => r.status.kind === 'restored' || r.status.kind === 'conflict')
          .map((r, n) =>
            item(
              n,
              r.path,
              r.size,
              r.status.kind === 'restored'
                ? { status: 'succeeded' }
                : { status: 'skipped', reason: 'conflict' },
              'restore',
            ),
          ),
      });
      return { restoreOperation: id, dryRun: false, items: results, journalError: false };
    }),
};
