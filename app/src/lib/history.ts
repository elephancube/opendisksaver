import en from './i18n/locales/en.json';
import type { MessageKey, Params } from './i18n/core';
import type {
  ActionKind,
  HardlinkUndoReport,
  HardlinkUndoStatus,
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

/**
 * Short, path-free text of a failure: the executor's message key (`failure.<key>`) when it
 * has one, else just the error code.
 */
export function failureMessage(code: number, message: string | null | undefined): Message {
  const key = `failure.${message ?? ''}`;
  if (message && known(key)) return { key, params: { code: hexCode(code) } };
  return { key: 'history.reason.failed', params: { code: hexCode(code) } };
}

/** A recycle item Windows deleted instead of moving it to the Recycle Bin (not restorable). */
export function isDeletedNotRecycled(outcome: Outcome | null): boolean {
  return outcome?.status === 'succeeded' && outcome.deletedNotRecycled === true;
}

/** Why an item was skipped, failed or not run; `null` when there is nothing to explain. */
export function reasonMessage(outcome: Outcome | null): Message | null {
  if (!outcome) return null;
  switch (outcome.status) {
    case 'succeeded':
      return outcome.deletedNotRecycled ? { key: 'history.reason.deletedNotRecycled' } : null;
    case 'skipped': {
      const key = `history.reason.${outcome.reason}`;
      if (known(key)) return { key };
      // Re-validation codes share the action screen's texts.
      const skip = `actions.skip.${outcome.reason}`;
      if (known(skip)) return { key: skip };
      // Hardlink replacement safeguards and undo refusals.
      for (const k of [`hardlink.refusal.${outcome.reason}`, `hardlink.undo.${outcome.reason}`]) {
        if (known(k)) return { key: k };
      }
      return { key: 'history.reason.other', params: { code: outcome.reason } };
    }
    case 'failed':
      return failureMessage(outcome.code, outcome.message);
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

/** Hardlink-replacement undo is offered for real operations with replaced files to separate. */
export function canHardlinkUndo(op: OperationSummary): boolean {
  return !op.dryRun && op.hardlinkUndoable > 0;
}

/** Text of one item of a hardlink undo report. */
export function hardlinkUndoStatusMessage(status: HardlinkUndoStatus): Message {
  switch (status.kind) {
    case 'failed':
      return {
        key: 'history.hardlinkUndo.status.failed',
        params: { code: hexCode(status.code) },
      };
    case 'refused': {
      const key = `hardlink.undo.${status.reason}`;
      if (known(key)) return { key };
      const refusal = `hardlink.refusal.${status.reason}`;
      if (known(refusal)) return { key: refusal };
      return { key: 'history.hardlinkUndo.status.refused', params: { code: status.reason } };
    }
    default:
      return { key: `history.hardlinkUndo.status.${status.kind}` };
  }
}

/** `undone` counts real undos, `simulated` dry-run ones; the rest were left as they were. */
export function hardlinkUndoTally(report: HardlinkUndoReport): {
  total: number;
  undone: number;
  simulated: number;
  problems: number;
} {
  let undone = 0;
  let simulated = 0;
  for (const item of report.items) {
    if (item.status.kind === 'undone') undone++;
    else if (item.status.kind === 'simulated') simulated++;
  }
  const total = report.items.length;
  return { total, undone, simulated, problems: total - undone - simulated };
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

/**
 * Items deleted permanently within an operation that was not a permanent delete as a whole
 * (a mixed operation, or recycle items Windows deleted); `null` when there are none.
 */
export function permanentInMixed(op: OperationSummary): { count: number; bytes: number } | null {
  return op.kind !== 'permanentDelete' && op.deletedPermanently.count > 0
    ? op.deletedPermanently
    : null;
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
