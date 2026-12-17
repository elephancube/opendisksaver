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
  return p.pending.items > 0 ? 'online.followUp.timeUp' : 'online.followUp.done';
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
