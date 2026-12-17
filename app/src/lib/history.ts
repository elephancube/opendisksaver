import en from './i18n/locales/en.json';
import type { MessageKey, Params } from './i18n/core';
import type {
  ActionKind,
  OperationSummary,
  Outcome,
  RestoreReport,
  RestoreStatus,
  StartupReport,
} from './api';

/** Item outcome, with `pending` for an intent without a result (the app ended). */
export type OutcomeKind = Outcome['status'] | 'pending';

/** A message key plus its parameters. */
export interface Message {
  key: MessageKey;
  params?: Params;
}

/** Operations per page in the history list. */
export const OPERATION_PAGE = 50;
/** Items per page when an operation is expanded. */
export const ITEM_PAGE = 100;

function known(key: string): key is MessageKey {
  return key in en;
}

export function outcomeKind(outcome: Outcome | null): OutcomeKind {
  return outcome ? outcome.status : 'pending';
}

export function outcomeKey(outcome: Outcome | null): MessageKey {
  return `history.outcome.${outcomeKind(outcome)}`;
}

export function actionKey(kind: ActionKind): MessageKey {
  return `history.kind.${kind}`;
}

/** Windows error codes read best in hex (`0x80070020`). */
export function hexCode(code: number): string {
  return `0x${(code >>> 0).toString(16).toUpperCase().padStart(8, '0')}`;
}

/** Why an item was skipped, failed or not run; `null` when there is nothing to explain. */
export function reasonMessage(outcome: Outcome | null): Message | null {
  if (!outcome) return null;
  switch (outcome.status) {
    case 'skipped': {
      const key = `history.reason.${outcome.reason}`;
      return known(key)
        ? { key }
        : { key: 'history.reason.other', params: { code: outcome.reason } };
    }
    case 'failed':
      return { key: 'history.reason.failed', params: { code: hexCode(outcome.code) } };
    case 'notRun':
      return { key: `history.reason.notRun.${outcome.reason}` };
    default:
      return null;
  }
}

/** Undo is offered for real (not dry-run) operations with items still in the Recycle Bin. */
export function canUndo(op: OperationSummary): boolean {
  return !op.dryRun && op.kind !== 'restore' && op.restorable > 0;
}

/** How the operation ended; `unfinished` if it has no end record (still running or crashed). */
export function endKey(op: OperationSummary): MessageKey {
  return `history.end.${op.endStatus ?? 'unfinished'}`;
}

/** Non-zero per-outcome counts in display order. */
export function outcomeCounts(
  op: OperationSummary,
): { kind: OutcomeKind; count: number; bytes: number }[] {
  const rows: { kind: OutcomeKind; count: number; bytes: number }[] = [
    { kind: 'succeeded', ...op.succeeded },
    { kind: 'simulated', ...op.simulated },
    { kind: 'skipped', ...op.skipped },
    { kind: 'failed', ...op.failed },
    { kind: 'notRun', ...op.notRun },
    { kind: 'pending', ...op.pending },
  ];
  return rows.filter((r) => r.count > 0);
}

export function restoreStatusMessage(status: RestoreStatus): Message {
  if (status.kind === 'failed') {
    return { key: 'history.restore.status.failed', params: { code: hexCode(status.code) } };
  }
  return { key: `history.restore.status.${status.kind}` };
}

/** `restored` counts real restores, `simulated` dry-run ones; the rest were not put back. */
export function restoreTally(report: RestoreReport): {
  total: number;
  restored: number;
  simulated: number;
  problems: number;
} {
  let restored = 0;
  let simulated = 0;
  for (const item of report.items) {
    if (item.status.kind === 'restored') restored++;
    else if (item.status.kind === 'simulated') simulated++;
  }
  const total = report.items.length;
  return { total, restored, simulated, problems: total - restored - simulated };
}

/** Totals of the startup notice: interrupted operations and their items of unknown state. */
export function interruptedTotals(report: StartupReport | null): {
  operations: number;
  items: number;
  bytes: number;
} {
  const ops = report?.incomplete ?? [];
  return {
    operations: ops.length,
    items: ops.reduce((n, o) => n + o.pendingItems, 0),
    bytes: ops.reduce((n, o) => n + o.pendingBytes, 0),
  };
}
