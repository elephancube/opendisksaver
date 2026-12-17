import type { Api, NodeRow, Settings, SettingsView, TreemapNode, VolumeEntry } from './api';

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
  },
];

const rows: NodeRow[] = [
  { id: 1, name: 'Users', size: 30 * GB },
  { id: 2, name: 'Windows', size: 20 * GB },
].map(({ id, name, size }) => ({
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
}));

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
  journal_retention_days: 90,
};
let storedSettings = structuredClone(defaultSettings);
const settingsView = (settings: Settings): SettingsView => ({
  settings: structuredClone(settings),
  dryRunForced: false,
  effectiveDryRun: settings.dry_run,
});

/** Test hook: when set, fast scans report this fallback reason and run as standard scans. */
export const mockControl: { fallbackReason: string | null } = { fallbackReason: null };

export const mockApi: Api = {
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
    });
  },
  getSettings: () => Promise.resolve(settingsView(storedSettings)),
  getDefaultSettings: () => Promise.resolve(settingsView(defaultSettings)),
  updateSettings(settings) {
    storedSettings = structuredClone(settings);
    return Promise.resolve(settingsView(storedSettings));
  },
  getBreadcrumbs: (_scanId, node) =>
    Promise.resolve([
      { id: 0, name: 'C:\\' },
      ...rows.filter((r) => r.id === node).map((r) => ({ id: r.id, name: r.name })),
    ]),
};
