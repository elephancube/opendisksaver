import type {
  Api,
  NodeRow,
  RuleGroup,
  Settings,
  SettingsView,
  TreemapNode,
  VerdictSummary,
  VolumeEntry,
} from './api';
import { actionMockControl, actionsMock } from './actions.mock';
import { duplicatesMock } from './duplicates.mock';
import { historyMock } from './history.mock';
import { onlineMock } from './online.mock';

const GB = 1024 ** 3;

const volumes: VolumeEntry[] = [
  {
    info: {
      guid: '\\\\?\\Volume{00000000-0000-0000-0000-00000000000c}\\',
      serial: 1,
      fsKind: 'ntfs',
      fsIdStable: true,
      label: 'Windows',
      total: 476 * GB,
      free: 132 * GB,
    },
    mountPath: 'C:\\',
    driveType: 'fixed',
    locked: false,
    cloudDrive: null,
  },
  {
    info: {
      guid: '\\\\?\\Volume{00000000-0000-0000-0000-00000000000d}\\',
      serial: 2,
      fsKind: 'refs',
      fsIdStable: true,
      label: 'Data',
      total: 931 * GB,
      free: 640 * GB,
    },
    mountPath: 'D:\\',
    driveType: 'fixed',
    locked: true,
    cloudDrive: null,
  },
];

const rows: NodeRow[] = [
  { id: 1, name: 'Users', size: 30 * GB, verdict: 'unclassified' as const },
  { id: 2, name: 'Windows', size: 20 * GB, verdict: 'keep' as const },
].map(({ id, name, size, verdict }) => ({
  id,
  name,
  kind: 'dir',
  logical: size,
  allocated: size,
  fileCount: 100,
  dirCount: 10,
  modified: null,
  cloud: false,
  onlineOnly: false,
  hasChildren: false,
  verdict,
  removed: false,
}));

const tally = (files: number, bytes: number) => ({ files, logical: bytes, allocated: bytes });
const verdictSummary: VerdictSummary = {
  totals: [
    { verdict: 'onlineOnlyCandidate', tally: tally(800, 6 * GB) },
    { verdict: 'safeToDelete', tally: tally(1200, 3 * GB) },
    { verdict: 'review', tally: tally(4, 6 * GB) },
    { verdict: 'keep', tally: tally(90000, 40 * GB) },
    { verdict: 'unclassified', tally: tally(5000, 1 * GB) },
  ],
  reviewCondition: tally(2, 4 * GB),
  keep: {
    denied: tally(80000, 30 * GB),
    unregisteredSyncFolder: tally(0, 0),
    syncFolder: tally(0, 0),
    cloudPinned: tally(200, 2 * GB),
    cloudExcluded: tally(10, 1000),
    cloudNotInSync: tally(3, 5000),
    cloudUnknown: tally(0, 0),
    cloudOnlineOnly: tally(9000, 0),
    cloudProviderNotSupported: tally(0, 0),
    cloudPlaceholder: tally(0, 0),
    notIndividuallyScanned: tally(0, 0),
  },
  syncRoots: [
    {
      name: 'OneDrive - Personal',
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
      tally: tally(10013, 8 * GB),
      cloud: {
        candidates: tally(800, 6 * GB),
        candidatesByAge: {
          overOneYear: tally(500, 4 * GB),
          over90Days: tally(200, 1.5 * GB),
          recent: tally(100, 0.5 * GB),
          unknown: tally(0, 0),
        },
        pinned: tally(200, 2 * GB),
        onlineOnly: tally(9000, 0),
        notInSync: tally(3, 5000),
        excluded: tally(10, 1000),
        unknown: tally(0, 0),
        providerNotSupported: tally(0, 0),
      },
    },
  ],
  discoveryWarnings: [],
  disabledRules: 0,
  folderOnly: false,
};
const ruleGroups: RuleGroup[] = [
  {
    ruleId: 'dev.node_modules',
    verdict: 'safeToDelete',
    risk: 'low',
    regenerable: true,
    descriptionEn: 'npm packages (reinstalled by npm install)',
    descriptionJa: 'npm のパッケージ（npm install で再取得）',
    tally: tally(1200, 3 * GB),
    folderCount: 2,
  },
  {
    ruleId: 'browser.cache',
    verdict: 'safeToDelete',
    risk: 'medium',
    regenerable: true,
    descriptionEn: 'Browser caches (rebuilt as pages are visited)',
    descriptionJa: 'ブラウザーのキャッシュ（閲覧すると再作成）',
    tally: tally(3000, 1 * GB),
    folderCount: 1,
  },
  {
    ruleId: 'review.old_large',
    verdict: 'review',
    risk: 'high',
    regenerable: false,
    descriptionEn: 'Large files not changed for a year',
    descriptionJa: '1年以上更新されていない大きなファイル',
    tally: tally(4, 6 * GB),
    folderCount: 1,
  },
];

const SCAN_ID = 1;

const defaultSettings: Settings = {
  schema_version: 1,
  language: 'system',
  review: { min_age_days: 365, min_size_bytes: GB },
  bulk: { count: 1000, bytes: 10 * GB },
  duplicate_min_size_bytes: 1024 ** 2,
  dry_run: false,
  ai_templates: [
    { name: 'ChatGPT', url: 'https://chatgpt.com/?q={query}' },
    { name: 'Claude', url: 'https://claude.ai/new?q={query}' },
    { name: 'Google AI Mode', url: 'https://www.google.com/search?udm=50&q={query}' },
  ],
  ai_consent: false,
  ai_file_name_only: false,
  journal_retention_days: 90,
  online_only_follow_up_minutes: 5,
};
let storedSettings = structuredClone(defaultSettings);
const settingsView = (settings: Settings): SettingsView => ({
  settings: structuredClone(settings),
  dryRunForced: false,
  effectiveDryRun: settings.dry_run,
});

/** Test hook: when set, fast scans report this fallback reason and run as standard scans. */
export const mockControl: { fallbackReason: string | null } = { fallbackReason: null };

/** URLs the mock "opened" (nothing is opened in a browser or in tests). */
export const openedUrls: string[] = [];
/** Nodes passed to `revealInExplorer` in mock mode. */
export const revealed: { scanId: number; node: number }[] = [];
/** History items passed to `historyReveal` in mock mode. */
export const revealedHistory: { opId: unknown; index: number }[] = [];

export const mockApi: Api = {
  ...historyMock,
  ...actionsMock,
  ...onlineMock,
  ...duplicatesMock,
  appInfo: () => Promise.resolve({ version: '0.0.0-mock', elevated: false, os: 'mock' }),
  listVolumes: () => Promise.resolve(structuredClone(volumes)),
  scanStart(_mountPath, fast, onProgress) {
    const totals = { files: 0, dirs: 0, bytesLogical: 0, bytesAllocated: 0, skipped: 0 };
    const fallbackReason = fast ? mockControl.fallbackReason : null;
    setTimeout(() => {
      if (fallbackReason) onProgress({ kind: 'fallback', scanId: SCAN_ID, reason: fallbackReason });
      onProgress({
        kind: 'completed',
        scanId: SCAN_ID,
        summary: {
          elevated: false,
          method: fast && !fallbackReason ? 'mft' : 'walk',
          fallbackReason,
          startedAtMs: 0,
          finishedAtMs: 0,
          durationMs: 0,
          totals,
          skipped: 0,
          skippedByReason: [],
          notFollowedLinks: 0,
          unexpandedDirs: 0,
          unknownReparse: 0,
          orphaned: 0,
          folderOnly: false,
          volumeLabel: 'Windows',
        },
      });
    }, 0);
    return Promise.resolve(SCAN_ID);
  },
  scanCancel: () => Promise.resolve(),
  getChildren: (_scanId, _node, _mode, _sort, offset, limit) =>
    Promise.resolve({ items: rows.slice(offset, offset + limit), total: rows.length, offset }),
  getTreemap: (_scanId, node) =>
    Promise.resolve<TreemapNode>({
      id: node,
      name: 'C:\\',
      size: rows.reduce((a, r) => a + r.logical, 0),
      kind: 'dir',
      children: rows.map((r) => ({
        id: r.id,
        name: r.name,
        size: r.logical,
        kind: 'dir',
        children: [],
        otherCount: null,
        cloud: false,
        onlineOnly: false,
        cloudBytes: 0,
      })),
      otherCount: null,
      cloud: false,
      onlineOnly: false,
      cloudBytes: 0,
    }),
  getNode: (_scanId, node) => {
    const row = rows.find((r) => r.id === node) ?? rows[0]!;
    return Promise.resolve({
      row,
      path: `C:\\${row.name}`,
      names: [`C:\\${row.name}`],
      linkOwner: null,
      attrs: 16,
      reparseTag: 0,
      created: null,
      modified: null,
      accessed: null,
      linkCount: null,
      verdict: null,
    });
  },
  getSettings: () => Promise.resolve(settingsView(storedSettings)),
  getDefaultSettings: () => Promise.resolve(settingsView(defaultSettings)),
  updateSettings(settings) {
    storedSettings = structuredClone(settings);
    actionMockControl.dryRun = settings.dry_run;
    return Promise.resolve(settingsView(storedSettings));
  },
  openExternalUrl(url) {
    openedUrls.push(url);
    return Promise.resolve();
  },
  openProjectPage() {
    openedUrls.push('https://github.com/elephancube/opendisksaver');
    return Promise.resolve();
  },
  getVerdictSummary: () => Promise.resolve(structuredClone(verdictSummary)),
  getRuleGroups: () => Promise.resolve(structuredClone(ruleGroups)),
  getCloudCaches: () => Promise.resolve({ caches: [], warnings: [] }),
  getRuleFolders: (_scanId, ruleId, offset, limit) => {
    const items =
      ruleId === 'dev.node_modules'
        ? [
            { node: 11, path: 'C:\\Users\\Me\\a\\node_modules', tally: tally(800, 2 * GB) },
            { node: 12, path: 'D:\\work\\b\\node_modules', tally: tally(400, 1 * GB) },
          ]
        : [{ node: 13, path: 'C:\\Users\\Me\\Videos\\old', tally: tally(4, 6 * GB) }];
    return Promise.resolve({
      items: items.slice(offset, offset + limit),
      total: items.length,
      offset,
    });
  },
  revealInExplorer(scanId, node) {
    revealed.push({ scanId, node });
    return Promise.resolve();
  },
  historyReveal(opId, index) {
    revealedHistory.push({ opId, index });
    return Promise.resolve();
  },
  getBreadcrumbs: (_scanId, node) =>
    Promise.resolve([
      { id: 0, name: 'C:\\' },
      ...rows.filter((r) => r.id === node).map((r) => ({ id: r.id, name: r.name })),
    ]),
};
