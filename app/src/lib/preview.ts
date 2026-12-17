import en from './i18n/locales/en.json';
import type { MessageKey, Params } from './i18n/core';
import type {
  Excluded,
  ExecutionSummary,
  NotRecyclableReason,
  PreviewSummary,
  PreviewWarning,
  RuleGroup,
  SyncRootSource,
  VerdictSummary,
  VolumeBin,
} from './api';

/** A message key plus its parameters. */
export interface Message {
  key: MessageKey;
  params?: Params;
}

/** Rows per page in the preview / result lists. */
export const PAGE_SIZE = 50;

function known(key: string): key is MessageKey {
  return key in en;
}

/** `prefix.code` if such a message exists; unknown backend codes fall back to `fallback`. */
export function codeMessage(prefix: string, code: string, fallback?: string): Message {
  const key = `${prefix}.${code}`;
  if (known(key)) return { key };
  return { key: 'actions.unknownCode', params: { code: fallback ?? code } };
}

/** Text for a preview warning (count and size parameters are pre-formatted by the caller). */
export function warningMessage(
  w: PreviewWarning,
  fmt: { number: (n: number) => string; bytes: (n: number) => string },
): Message {
  const key = `actions.warning.${w.kind}` as MessageKey;
  switch (w.kind) {
    case 'notRecyclable':
    case 'overflow':
      return { key, params: { count: fmt.number(w.items), size: fmt.bytes(w.logical) } };
    case 'hardlinks':
    case 'syncItemsExcluded':
    case 'manualPicks':
      return { key, params: { count: fmt.number(w.items) } };
    case 'syncDiscoveryIncomplete':
      return { key, params: { sources: w.sources.map(syncSourceLabel).join(', ') } };
    case 'pinnedIncluded':
    case 'alreadyUnpinned':
      return { key, params: { count: fmt.number(w.items), size: fmt.bytes(w.allocated) } };
    default:
      return { key };
  }
}

/** Name of a sync-folder discovery source (product names; not translated). */
export function syncSourceLabel(source: SyncRootSource): string {
  switch (source) {
    case 'cloudFiles':
      return 'Cloud Files';
    case 'oneDriveEnvironment':
      return 'OneDrive';
    case 'dropboxInfo':
      return 'Dropbox';
    case 'googleDriveMirror':
    case 'googleDriveStream':
      return 'Google Drive';
  }
}

/**
 * Warnings to list. `dryRun` is shown as a banner and `permanentDeleteIrreversible` next to
 * the opt-in, so neither is repeated in the list.
 */
export function listedWarnings(summary: PreviewSummary): PreviewWarning[] {
  return summary.warnings.filter(
    (w) => w.kind !== 'dryRun' && w.kind !== 'permanentDeleteIrreversible',
  );
}

/** Reason text of an excluded selection, with the deny reason or blocker detail appended. */
export function excludedMessages(x: Excluded): Message[] {
  const out: Message[] = [codeMessage('actions.exclude', x.reason)];
  if (x.reason === 'denied' && x.deny) out.push(codeMessage('actions.deny', x.deny));
  if (x.blocker) {
    out.push({
      key: 'actions.blockedBy',
      params: { path: x.blocker.path, count: x.blocker.count },
    });
    out.push(codeMessage('actions.exclude', x.blocker.reason));
    if (x.blocker.reason === 'denied' && x.blocker.deny) {
      out.push(codeMessage('actions.deny', x.blocker.deny));
    }
  }
  return out;
}

export function notRecyclableMessage(reason: NotRecyclableReason): Message {
  return codeMessage('actions.notRecyclableReason', reason);
}

/**
 * Whether Execute may be pressed. The backend validates the typed count again; this only
 * keeps the button disabled until the entry plausibly matches.
 */
export function canExecute(summary: PreviewSummary, typed: string): boolean {
  if (summary.items <= 0) return false;
  if (executionBlocked(summary)) return false;
  if (summary.bulk === null) return true;
  return typed.trim() === summary.bulk.expected;
}

/**
 * Real execution is refused (sync-folder discovery was incomplete: a sync folder it missed
 * would not be protected); dry runs may still run. The backend refuses it as well.
 */
export function executionBlocked(summary: PreviewSummary): boolean {
  return summary.syncDiscoveryIncomplete && !summary.dryRun;
}

/** What to send as the typed confirmation: `null` when none is required. */
export function typedConfirmation(summary: PreviewSummary, typed: string): string | null {
  return summary.bulk === null ? null : typed.trim();
}

/** Used share of a Recycle Bin in 0..1 (null when capacity or usage is unknown / zero). */
export function binFill(bin: VolumeBin): number | null {
  if (bin.capacity === null || bin.capacity <= 0 || bin.used === null) return null;
  return Math.min(1, bin.used / bin.capacity);
}

/**
 * Display name of a volume: its mount path when known (`C:\` shows as `C:`, a folder mount
 * as its path), else the drive letter of the key, else the key.
 */
export function volumeName(key: string, mountPath: string | null | undefined): string {
  if (mountPath) {
    const m = /^(?:\\\\\?\\)?([a-z]:)\\?$/i.exec(mountPath);
    return m ? m[1].toUpperCase() : mountPath.replace(/\\$/, '');
  }
  return volumeLabel(key);
}

/**
 * `volumeName` for a message that puts its own `:` after the volume (`{volume}: …`): a
 * drive letter loses its colon so the line reads `X: …`, not `X:: …`.
 */
export function volumeLead(key: string, mountPath: string | null | undefined): string {
  return volumeName(key, mountPath).replace(/:$/, '');
}

/** Display name of a volume key: the drive letter when the key has one, else the key. */
export function volumeLabel(key: string): string {
  const m = /^(?:\\\\\?\\)?([a-z]:)/i.exec(key);
  return m ? m[1].toUpperCase() : key;
}

/** Free space gained (positive) or lost between `before` and `after`; null when unknown. */
export function freeSpaceDelta(sp: { before: number | null; after: number | null }): number | null {
  return sp.before === null || sp.after === null ? null : sp.after - sp.before;
}

export interface ResultRow {
  key: 'succeeded' | 'simulated' | 'skipped' | 'failed' | 'notRun';
  items: number;
  logical: number;
}

/** The outcome rows to show: simulated for a dry run, succeeded otherwise; zero rows hidden. */
export function resultRows(s: ExecutionSummary): ResultRow[] {
  const rows: ResultRow[] = s.dryRun
    ? [{ key: 'simulated', items: s.simulated.items, logical: s.simulated.logical }]
    : [{ key: 'succeeded', items: s.succeeded.items, logical: s.succeeded.logical }];
  rows.push(
    { key: 'skipped', items: s.skipped.items, logical: s.skipped.logical },
    { key: 'failed', items: s.failed.items, logical: s.failed.logical },
    { key: 'notRun', items: s.notRun.items, logical: s.notRun.logical },
  );
  return rows.filter((r, i) => i < 3 || r.items > 0);
}

/** Rule groups of one verdict, safest and biggest first. */
export function groupsOf(groups: RuleGroup[], verdict: RuleGroup['verdict']): RuleGroup[] {
  const order = { low: 0, medium: 1, high: 2 } as const;
  return groups
    .filter((g) => g.verdict === verdict)
    .sort((a, b) => order[a.risk] - order[b.risk] || b.tally.allocated - a.tally.allocated);
}

/** Total of the sync folders found in the scan (bytes, by `pick`). */
export function syncFolderBytes(
  summary: VerdictSummary,
  pick: 'logical' | 'allocated' = 'allocated',
): number {
  return summary.syncRoots.filter((r) => r.foundInScan).reduce((a, r) => a + r.tally[pick], 0);
}
