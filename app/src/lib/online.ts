import type { MessageKey } from './i18n/core';
import type {
  DehydrationStatus,
  FollowUpProgress,
  OnlineOnlySummary,
  OperationSummary,
  PreviewWarning,
  RepinReport,
  RepinStatus,
} from './api';
import type { SizeTally } from './bindings/SizeTally';
import type { SyncRootSummary } from './bindings/SyncRootSummary';
import { hexCode, type Message } from './history';
import { codeMessage } from './preview';

/**
 * Real execution is refused (sync-folder discovery was incomplete); dry runs may still run.
 * The backend refuses it as well.
 */
export function onlineBlocked(summary: OnlineOnlySummary): boolean {
  return summary.syncDiscoveryIncomplete && !summary.dryRun;
}

/** Whether "Make online-only" may be pressed (the backend checks everything again). */
export function canExecuteOnline(summary: OnlineOnlySummary, typed: string): boolean {
  if (summary.files <= 0 || onlineBlocked(summary)) return false;
  if (summary.bulk === null) return true;
  return typed.trim() === summary.bulk.expected;
}

/** Warnings to list (`dryRun` is shown as a banner). */
export function onlineWarnings(summary: OnlineOnlySummary): PreviewWarning[] {
  return summary.warnings.filter((w) => w.kind !== 'dryRun');
}

/** Text of one file's follow-up state. */
export function followUpStatusMessage(status: DehydrationStatus): Message {
  switch (status.status) {
    case 'freed':
      return { key: 'online.followUp.status.freed' };
    case 'pending':
      return { key: `online.followUp.status.pending.${status.reason}` };
    case 'failed':
      return { key: `online.followUp.status.failed.${status.reason}` };
  }
}

/** Free space gained since the operation started (`null` when not measured). */
export function freedSoFar(p: FollowUpProgress): number | null {
  return p.freeBefore === null || p.freeNow === null ? null : p.freeNow - p.freeBefore;
}

/** Heading of the follow-up state. */
export function followUpHeadline(p: FollowUpProgress): MessageKey {
  if (!p.finished) return 'online.followUp.running';
  if (p.stopped) return 'online.followUp.stopped';
  if (p.pending.items === 0) return 'online.followUp.done';
  // Only files left to the provider's own schedule (they are not waited for).
  if (p.pending.items === p.providerSchedule) return 'online.followUp.doneProvider';
  return 'online.followUp.timeUp';
}

/** "Pin again" is offered for real unpin operations with files still unpinned. */
export function canRepin(op: OperationSummary): boolean {
  return !op.dryRun && op.kind === 'unpin' && op.repinnable > 0;
}

export function repinStatusMessage(status: RepinStatus): Message {
  switch (status.kind) {
    case 'failed':
      return { key: 'history.repin.status.failed', params: { code: hexCode(status.code) } };
    case 'refused': {
      const m = codeMessage('actions.skip', status.reason);
      return m.key === 'actions.unknownCode'
        ? { key: 'history.reason.other', params: { code: status.reason } }
        : m;
    }
    default:
      return { key: `history.repin.status.${status.kind}` };
  }
}

/** Repinned (or simulated) items of a report and the total. */
export function repinTally(report: RepinReport): { total: number; done: number } {
  const done = report.items.filter(
    (i) => i.status.kind === 'repinned' || i.status.kind === 'simulated',
  ).length;
  return { total: report.items.length, done };
}

// ---------------------------------------------------------------------------------------------
// Proposal screen (spec 9.2, 9.4, 9.5)
// ---------------------------------------------------------------------------------------------

/** Days of the age selections offered by the proposal. */
export const AGE_DAYS_YEAR = 365;
export const AGE_DAYS_QUARTER = 90;

/** What the proposal opens the (unchanged) preview with. */
export interface OnlineLaunch {
  nodes: number[];
  /** Only files not used for at least this many days. */
  minAgeDays: number | null;
  /** The pinned opt-in starts checked (the user pressed "Unpin to free N more"). */
  allowPinned: boolean;
}

/** One-click age selection of a sync folder. */
export interface AgeChoice {
  days: number;
  tally: SizeTally;
}

export function addTally(a: SizeTally, b: SizeTally): SizeTally {
  return {
    files: a.files + b.files,
    logical: a.logical + b.logical,
    allocated: a.allocated + b.allocated,
  };
}

/**
 * The "free only what has not been used for N days" choices of a root, longest first. The
 * 90-day choice includes the files over a year; it is left out when it would not differ from
 * the one-year choice, and both are left out when empty.
 */
export function ageChoices(root: SyncRootSummary): AgeChoice[] {
  const by = root.cloud.candidatesByAge;
  const year = by.overOneYear;
  const quarter = addTally(by.over90Days, year);
  const out: AgeChoice[] = [];
  if (year.files > 0) out.push({ days: AGE_DAYS_YEAR, tally: year });
  if (by.over90Days.files > 0) out.push({ days: AGE_DAYS_QUARTER, tally: quarter });
  return out;
}

/** Sync folders of the scan by what the proposal does with them. */
export interface RootGroups {
  /**
   * Registered, supported: what could be freed is shown. Only roots with `appCanUnpin` get
   * the buttons; the others (Dropbox) get advice to use the service's own command.
   */
  offered: SyncRootSummary[];
  /** Registered but online-only is not offered for the service: information only. */
  infoOnly: SyncRootSummary[];
  /** Not registered with the Cloud Files API: never touched (§9.5). */
  untouched: SyncRootSummary[];
}

export function groupRoots(roots: SyncRootSummary[]): RootGroups {
  const g: RootGroups = { offered: [], infoOnly: [], untouched: [] };
  for (const r of roots) {
    if (!r.foundInScan) continue;
    if (!r.registered) g.untouched.push(r);
    else if (r.onlineOnlySupported) g.offered.push(r);
    else g.infoOnly.push(r);
  }
  return g;
}

/**
 * This app may act on the folder itself. `false` for Dropbox: it undoes another app's
 * unpin, so the proposal only shows the size and points to Dropbox's own command.
 */
export function canActOnRoot(root: SyncRootSummary): boolean {
  return root.appCanUnpin;
}

/** A folder can be launched when the scan has its node and something to free. */
export function canLaunchRoot(root: SyncRootSummary): boolean {
  return canActOnRoot(root) && root.node !== null && root.cloud.candidates.files > 0;
}

/** The pinned box ("Unpin to free N GB more") is shown when pinned files exist. */
export function canLaunchPinned(root: SyncRootSummary): boolean {
  return canActOnRoot(root) && root.node !== null && root.cloud.pinned.files > 0;
}

export function launchRoot(
  root: SyncRootSummary,
  opts: { minAgeDays?: number; allowPinned?: boolean } = {},
): OnlineLaunch | null {
  if (root.node === null || !canActOnRoot(root)) return null;
  return {
    nodes: [root.node],
    minAgeDays: opts.minAgeDays ?? null,
    allowPinned: opts.allowPinned ?? false,
  };
}

/** Total of what the offered folders could free (allocated bytes). */
export function totalFreeable(roots: SyncRootSummary[]): number {
  return roots.reduce((s, r) => s + r.cloud.candidates.allocated, 0);
}

function normalizePath(p: string): string {
  return p
    .replace(/\//g, '\\')
    .replace(/^\\\\\?\\/, '')
    .replace(/^[A-Za-z]:/, '')
    .replace(/^\\+/, '')
    .replace(/\\+$/, '')
    .toLowerCase();
}

/** `path` is `root` or lies below it (case-insensitive, drive prefix ignored). */
export function pathInRoot(path: string, root: string): boolean {
  const p = normalizePath(path);
  const r = normalizePath(root);
  if (r === '') return false;
  return p === r || p.startsWith(`${r}\\`);
}

/**
 * Whether "Make online-only…" is offered for the picked nodes (their display paths): at
 * least one lies in a registered sync folder this app may act on (not Dropbox). Only a hint
 * for the button; the backend still applies every gate to every file and reports what it
 * left out (Dropbox files of a mixed pick as `providerManaged`).
 */
export function onlineActionOffered(paths: string[], roots: SyncRootSummary[]): boolean {
  const offered = groupRoots(roots).offered.filter(canActOnRoot);
  return paths.some((p) => offered.some((r) => pathInRoot(p, r.path)));
}
