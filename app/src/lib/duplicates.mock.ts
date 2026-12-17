import type {
  Api,
  DuplicateFileRow,
  DuplicateGroupRow,
  DuplicateSummary,
  ExecutionSummary,
  GroupPick,
  HardlinkExcluded,
  HardlinkPreviewHandle,
  HardlinkRow,
  HardlinkSummary,
  ItemResult,
  KeepPlan,
  KeepPolicy,
  KeepRequest,
  PlannedGroup,
  SkippedGroup,
} from './api';
import { actionMockControl, actionsMock } from './actions.mock';

/**
 * Browser mock of duplicate detection and hardlink replacement. Four hand-made groups (a
 * 3-copy video, an ISO whose second copy has an alternate stream, a hardlinked archive and a
 * pair with unknown dates) plus 120 generated pairs so paging, the bulk confirmation and the
 * "reclaimable" ranking can be tried. Picks are validated like the backend does: a batch that
 * would remove every copy of a group is rejected with `duplicates.allCopies`.
 */
type DuplicatesApi = Pick<
  Api,
  | 'duplicatesStart'
  | 'duplicatesCancel'
  | 'duplicatesSummary'
  | 'duplicatesGroups'
  | 'duplicatesGroupFiles'
  | 'duplicatesPlan'
  | 'duplicatesRecyclePreview'
  | 'duplicatesHardlinkPreview'
  | 'hardlinkPreview'
  | 'hardlinkPreviewItems'
  | 'hardlinkPreviewExcluded'
  | 'hardlinkExecute'
  | 'hardlinkCancel'
  | 'hardlinkResultItems'
>;

const MB = 1024 ** 2;
const GB = 1024 ** 3;
const DAY = 24 * 60 * 60 * 1000;
const t0 = Date.UTC(2026, 11, 1);

interface MockFile extends DuplicateFileRow {
  /** Mock only: other names inside the scan are recycled together with this one. */
  group: number;
}

interface MockGroup {
  size: number;
  hash: string;
  files: MockFile[];
}

function file(
  group: number,
  node: number,
  path: string,
  size: number,
  daysAgo: number | null,
  extra: Partial<DuplicateFileRow> = {},
): MockFile {
  return {
    group,
    node,
    path,
    otherPaths: [],
    allocated: size,
    freeable: size,
    modified: daysAgo === null ? null : t0 - daysAgo * DAY,
    linkCount: 1,
    streamCount: null,
    verdict: 'unclassified',
    ...extra,
  };
}

function build(): MockGroup[] {
  const groups: MockGroup[] = [
    {
      size: 640 * MB,
      hash: 'a1'.repeat(32),
      files: [
        file(0, 101, 'D:\\Backup\\2024\\holiday.mp4', 640 * MB, 300),
        file(0, 102, 'D:\\Backup\\2024\\holiday-copy.mp4', 640 * MB, 200),
        file(0, 103, 'C:\\Users\\Me\\Videos\\holiday.mp4', 640 * MB, 700),
      ],
    },
    {
      size: 4 * GB,
      hash: 'b2'.repeat(32),
      files: [
        file(1, 201, 'C:\\Users\\Me\\Downloads\\installer.iso', 4 * GB, 90),
        file(1, 202, 'D:\\ISO\\installer.iso', 4 * GB, 20, { streamCount: 1 }),
      ],
    },
    {
      size: 300 * MB,
      hash: 'c3'.repeat(32),
      files: [
        file(2, 301, 'C:\\Users\\Me\\Documents\\photos.zip', 300 * MB, 40, {
          otherPaths: ['C:\\Users\\Me\\Pictures\\photos.zip'],
          linkCount: 2,
        }),
        file(2, 302, 'C:\\Users\\Me\\Desktop\\photos.zip', 300 * MB, 10),
      ],
    },
    {
      size: 80 * MB,
      hash: 'd4'.repeat(32),
      files: [
        file(3, 401, 'D:\\Projects\\a\\dataset.bin', 80 * MB, null),
        file(3, 402, 'D:\\Projects\\b\\dataset.bin', 80 * MB, null, { verdict: 'review' }),
      ],
    },
  ];
  for (let i = 0; i < 120; i++) {
    const g = groups.length;
    const size = (2 + (i % 40)) * MB;
    groups.push({
      size,
      hash: i.toString(16).padStart(2, '0').repeat(32).slice(0, 64),
      files: [
        file(g, 1000 + i * 2, `D:\\Archive\\set-${i}\\file-${i}.dat`, size, 400 - i),
        file(g, 1001 + i * 2, `D:\\Archive\\set-${i}\\copy\\file-${i}.dat`, size, 100 + i),
      ],
    });
  }
  return groups;
}

let groups = build();
let removed = new Set<number>();
let running = false;
let cancelled = false;
let finished: DuplicateSummary | null = null;
let hlCancelled = false;

/** Test hook: back to the initial state. */
export function resetMockDuplicates(): void {
  groups = build();
  removed = new Set();
  running = false;
  cancelled = false;
  finished = null;
  hlPreviews.clear();
  hlCancelled = false;
}

const stale = () => Promise.reject({ code: 'duplicates.stale', params: {} });
const page = <T>(all: T[], offset: number, limit: number) => ({
  items: all.slice(offset, offset + limit),
  total: all.length,
  offset,
});

const live = (g: MockGroup) => g.files.filter((f) => !removed.has(f.node));
const reclaimableOf = (files: MockFile[]) =>
  files.reduce((a, f) => a + f.freeable, 0) - Math.min(...files.map((f) => f.freeable));

function summary(): DuplicateSummary {
  const gs = groups.filter((g) => live(g).length >= 2);
  return {
    groups: gs.length,
    files: gs.reduce((a, g) => a + live(g).length, 0),
    reclaimable: gs.reduce((a, g) => a + reclaimableOf(live(g)), 0),
    minSize: MB,
    candidates: 4200,
    candidateBytes: 90 * GB,
    hardlinkNames: 12,
    filesRead: 640,
    bytesRead: 31 * GB,
    changed: 1,
    cloudAtRead: 0,
    readFailed: 0,
    excluded: [
      { reason: 'tooSmall', files: 61000, bytes: 4 * GB },
      { reason: 'syncFolder', files: 900, bytes: 12 * GB },
    ],
  };
}

const sorted = () =>
  groups
    .filter((g) => live(g).length >= 2)
    .sort((a, b) => reclaimableOf(live(b)) - reclaimableOf(live(a)));

/** The group list as the UI sees it (indices follow the sorted order, like the backend). */
let order: MockGroup[] = [];
function refreshOrder() {
  order = sorted();
}

function choose(files: MockFile[], policy: KeepPolicy): MockFile {
  const known = (f: MockFile) => f.modified !== null;
  const ranked = [...files].sort((a, b) => {
    let byTime = 0;
    if (policy === 'oldest' || policy === 'newest') {
      if (known(a) !== known(b)) byTime = known(a) ? -1 : 1;
      else if (known(a) && known(b))
        byTime = policy === 'oldest' ? a.modified! - b.modified! : b.modified! - a.modified!;
    }
    return byTime || a.path.length - b.path.length;
  });
  return ranked[0]!;
}

function plan(request: KeepRequest): KeepPlan {
  const manual = new Map(request.manual.map((m) => [m.group, m.keep]));
  const wanted = request.groups ?? order.map((_, i) => i);
  const planned: PlannedGroup[] = [];
  const skipped: SkippedGroup[] = [];
  for (const index of new Set(wanted)) {
    const g = order[index];
    if (!g) {
      skipped.push({ group: index, reason: 'invalidGroup' });
      continue;
    }
    const files = live(g);
    if (files.length < 2) {
      skipped.push({ group: index, reason: 'tooFewCopies' });
      continue;
    }
    let keep: MockFile | undefined;
    if (manual.has(index)) {
      keep = files.find((f) => f.node === manual.get(index));
      if (!keep) {
        skipped.push({ group: index, reason: 'keepNotInGroup' });
        continue;
      }
    } else if (request.policy === 'manual') {
      skipped.push({ group: index, reason: 'noKeepChosen' });
      continue;
    } else keep = choose(files, request.policy);
    const rest = files.filter((f) => f !== keep);
    planned.push({
      group: index,
      keep: keep.node,
      remove: rest.map((f) => f.node),
      freedRecycle: rest.reduce((a, f) => a + f.freeable, 0),
      freedHardlink: rest.reduce(
        (a, f) => a + (f.otherPaths.length === 0 && (f.linkCount ?? 1) <= 1 ? f.freeable : 0),
        0,
      ),
    });
  }
  return {
    groups: planned,
    skipped,
    summary: {
      groups: planned.length,
      files: planned.reduce((a, g) => a + g.remove.length, 0),
      freedRecycle: planned.reduce((a, g) => a + g.freedRecycle, 0),
      freedHardlink: planned.reduce((a, g) => a + g.freedHardlink, 0),
      skipped: skipped.length,
    },
  };
}

/** Same checks as the backend; rejects the whole batch. */
function validate(picks: GroupPick[]): { error: string } | { files: Map<number, MockFile[]> } {
  const seen = new Set<number>();
  const byGroup = new Map<number, MockFile[]>();
  for (const p of picks) {
    const g = order[p.group];
    if (!g) return { error: 'duplicates.invalidGroup' };
    if (seen.has(p.group)) return { error: 'duplicates.duplicateGroup' };
    seen.add(p.group);
    const files = live(g);
    const rm = new Set(p.remove);
    if (files.length > 0 && files.every((f) => rm.has(f.node)))
      return { error: 'duplicates.allCopies' };
    if (p.keep === null) return { error: 'duplicates.noKeep' };
    if (!files.some((f) => f.node === p.keep)) return { error: 'duplicates.keepNotInGroup' };
    if (rm.has(p.keep)) return { error: 'duplicates.keepAlsoRemoved' };
    if (rm.size === 0) return { error: 'duplicates.nothingToRemove' };
    const rem = files.filter((f) => rm.has(f.node));
    if (rem.length !== rm.size) return { error: 'duplicates.removeNotInGroup' };
    byGroup.set(p.group, rem);
  }
  return { files: byGroup };
}

const reject = (code: string) => Promise.reject({ code, params: {} });

interface HlPreview {
  rows: HardlinkRow[];
  excluded: HardlinkExcluded[];
  summary: HardlinkSummary;
  results: ItemResult[] | null;
}
const hlPreviews = new Map<number, HlPreview>();
let nextHl = 0;

function hardlinkPreviewOf(picks: GroupPick[]): Promise<HardlinkPreviewHandle> {
  const v = validate(picks);
  if ('error' in v) return reject(v.error);
  const rows: HardlinkRow[] = [];
  const excluded: HardlinkExcluded[] = [];
  for (const p of picks) {
    const g = order[p.group]!;
    const keep = live(g).find((f) => f.node === p.keep)!;
    for (const f of v.files.get(p.group)!) {
      if (f.streamCount) {
        excluded.push({
          keep: keep.node,
          node: f.node,
          keepPath: keep.path,
          path: f.path,
          reason: 'alternateStreams',
          onKeep: false,
          deny: null,
        });
      } else if (f.otherPaths.length > 0) {
        excluded.push({
          keep: keep.node,
          node: f.node,
          keepPath: keep.path,
          path: f.path,
          reason: 'replaceHasLinks',
          onKeep: false,
          deny: null,
        });
      } else {
        rows.push({
          keep: keep.node,
          node: f.node,
          keepPath: keep.path,
          path: f.path,
          logical: g.size,
          freed: f.freeable,
        });
      }
    }
  }
  const counts = new Map<HardlinkExcluded['reason'], number>();
  for (const x of excluded) counts.set(x.reason, (counts.get(x.reason) ?? 0) + 1);
  const logical = rows.reduce((a, r) => a + r.logical, 0);
  const sum: HardlinkSummary = {
    items: rows.length,
    logical,
    freed: rows.reduce((a, r) => a + r.freed, 0),
    excluded: [...counts].map(([reason, items]) => ({ reason, items })),
    warnings: ['editsChangeAll', 'saveBreaksLink', 'backupDuplicates', 'freedAfterEmptying'],
    bulk:
      rows.length > 100
        ? {
            expected: String(rows.length),
            files: rows.length,
            logical,
            countThreshold: 100,
            bytesThreshold: 10 * GB,
            countExceeded: true,
            bytesExceeded: false,
          }
        : null,
    dryRun: actionMockControl.dryRun,
    syncDiscoveryIncomplete: false,
  };
  const id = ++nextHl;
  hlPreviews.set(id, { rows, excluded, summary: sum, results: null });
  return Promise.resolve({ previewId: id, summary: structuredClone(sum) });
}

const zeroTally = { items: 0, logical: 0, freed: 0 };

export const duplicatesMock: DuplicatesApi = {
  duplicatesStart(_scanId, onEvent) {
    if (running) return reject('duplicates.busy');
    running = true;
    cancelled = false;
    const stages = ['grouping', 'partial', 'full'] as const;
    let step = 0;
    const tick = () => {
      if (cancelled) {
        running = false;
        onEvent({ kind: 'cancelled' });
        return;
      }
      if (step < stages.length * 2) {
        const stage = stages[Math.floor(step / 2)]!;
        const half = step % 2 === 1;
        onEvent({
          kind: 'progress',
          progress: {
            stage,
            filesTotal: 1000,
            filesDone: half ? 1000 : 500,
            bytesTotal: stage === 'grouping' ? 0 : 10 * GB,
            bytesDone: stage === 'grouping' ? 0 : half ? 10 * GB : 5 * GB,
          },
        });
        step++;
        setTimeout(tick, 250);
        return;
      }
      running = false;
      refreshOrder();
      finished = summary();
      onEvent({ kind: 'finished', summary: structuredClone(finished) });
    };
    setTimeout(tick, 0);
    return Promise.resolve();
  },
  duplicatesCancel() {
    cancelled = true;
    return Promise.resolve();
  },
  duplicatesSummary: () => (finished ? Promise.resolve(summary()) : stale()),
  duplicatesGroups(_scanId, offset, limit) {
    if (!finished) return stale();
    refreshOrder();
    const rows: DuplicateGroupRow[] = order.map((g, index) => {
      const files = live(g);
      return {
        index,
        size: g.size,
        hash: g.hash,
        copies: files.length,
        reclaimable: reclaimableOf(files),
        allocated: files.reduce((a, f) => a + f.allocated, 0),
        firstPath: [...files].sort((a, b) => a.path.localeCompare(b.path))[0]!.path,
      };
    });
    return Promise.resolve(page(rows, offset, limit));
  },
  duplicatesGroupFiles(_scanId, group, offset, limit) {
    if (!finished) return stale();
    const g = order[group];
    if (!g) return reject('duplicates.invalidGroup');
    const files: DuplicateFileRow[] = live(g)
      .sort((a, b) => a.path.localeCompare(b.path))
      .map(({ group: _g, ...row }) => {
        void _g;
        return { ...row };
      });
    return Promise.resolve(page(files, offset, limit));
  },
  duplicatesPlan(_scanId, request) {
    if (!finished) return stale();
    refreshOrder();
    return Promise.resolve(plan(request));
  },
  duplicatesRecyclePreview(scanId, picks) {
    if (!finished) return stale();
    const v = validate(picks);
    if ('error' in v) return reject(v.error);
    const nodes = [...v.files.values()].flat().map((f) => f.node);
    return actionsMock.actionPreview(scanId, { nodes, rules: [] });
  },
  duplicatesHardlinkPreview(_scanId, picks) {
    if (!finished) return stale();
    return hardlinkPreviewOf(picks);
  },
  hardlinkPreview(_scanId, selection) {
    // Pairs are mapped to the picks they came from; unknown nodes are excluded.
    const picks: GroupPick[] = [];
    for (const sel of selection.groups) {
      const index = order.findIndex((g) => live(g).some((f) => f.node === sel.keep));
      if (index >= 0) picks.push({ group: index, keep: sel.keep, remove: sel.replace });
    }
    return hardlinkPreviewOf(picks);
  },
  hardlinkPreviewItems(previewId, offset, limit) {
    const p = hlPreviews.get(previewId);
    return p ? Promise.resolve(page(p.rows, offset, limit)) : reject('actions.stale');
  },
  hardlinkPreviewExcluded(previewId, offset, limit) {
    const p = hlPreviews.get(previewId);
    return p ? Promise.resolve(page(p.excluded, offset, limit)) : reject('actions.stale');
  },
  hardlinkExecute(previewId, typed, onEvent) {
    const p = hlPreviews.get(previewId);
    if (!p || p.results) return reject('actions.stale');
    if (p.summary.bulk && typed !== p.summary.bulk.expected)
      return reject('actions.confirmationMismatch');
    const dryRun = p.summary.dryRun;
    hlCancelled = false;
    const results: ItemResult[] = p.rows.map((r) => ({
      node: r.node,
      path: r.path,
      isDir: false,
      action: 'hardlinkReplace',
      outcome: dryRun
        ? { status: 'simulated' }
        : r.node % 17 === 0
          ? { status: 'skipped', reason: 'contentDiffers' }
          : { status: 'succeeded', recycleId: `$R${r.node}` },
      journaled: true,
      logical: r.logical,
      freed: r.freed,
    }));
    p.results = results;
    const count = (status: string) => results.filter((r) => r.outcome.status === status);
    const tally = (list: ItemResult[]) => ({
      items: list.length,
      logical: list.reduce((a, r) => a + r.logical, 0),
      freed: list.reduce((a, r) => a + r.freed, 0),
    });
    const skipped = count('skipped');
    const out: ExecutionSummary = {
      action: 'hardlinkReplace',
      operation: dryRun ? null : 'mock-op-hl',
      dryRun,
      status: results.length > 0 ? 'completed' : 'nothingToDo',
      stop: null,
      succeeded: tally(count('succeeded')),
      deletedPermanently: zeroTally,
      deletedNotRecycled: zeroTally,
      simulated: tally(count('simulated')),
      skipped: tally(skipped),
      failed: zeroTally,
      notRun: zeroTally,
      skippedByReason:
        skipped.length > 0
          ? [
              {
                reason: 'contentDiffers',
                items: skipped.length,
                logical: skipped.reduce((a, r) => a + r.logical, 0),
              },
            ]
          : [],
      space: [],
      recycledNeedsEmptying: !dryRun && count('succeeded').length > 0,
      journalComplete: true,
    };
    if (!dryRun) {
      for (const r of results) if (r.outcome.status === 'succeeded') removed.add(r.node);
    }
    const total = results.length;
    const batches = 3;
    let batch = 0;
    const tick = () => {
      batch++;
      const done = hlCancelled ? total : Math.ceil((total * batch) / batches);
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
      if (batch >= batches || hlCancelled) onEvent({ kind: 'finished', summary: out });
      else setTimeout(tick, 400);
    };
    setTimeout(tick, 0);
    return Promise.resolve();
  },
  hardlinkCancel() {
    hlCancelled = true;
    return Promise.resolve();
  },
  hardlinkResultItems(previewId, filter, offset, limit) {
    const p = hlPreviews.get(previewId);
    if (!p?.results) return reject('actions.stale');
    const rows = p.results.filter((r) => filter === 'all' || r.outcome.status === filter);
    return Promise.resolve(page(rows, offset, limit));
  },
};
