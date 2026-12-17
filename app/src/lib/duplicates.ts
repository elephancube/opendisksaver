import en from './i18n/locales/en.json';
import type { MessageKey, Params } from './i18n/core';
import type {
  DuplicateFileRow,
  DuplicateProgressSnapshot,
  DuplicateStage,
  GroupPick,
  HardlinkExcluded,
  HardlinkSummary,
  HardlinkWarning,
  KeepPlan,
  KeepPolicy,
  KeepRequest,
  SkipReason,
} from './api';

/** A message key plus its parameters. */
export interface Message {
  key: MessageKey;
  params?: Params;
}

/** Groups per page of the group list. */
export const GROUP_PAGE = 50;
/** Files per page of a group's details (groups with more copies load more on request). */
export const FILE_PAGE = 100;

/** Policies in the order the selector shows them. */
export const POLICIES: KeepPolicy[] = ['oldest', 'newest', 'shortestPath', 'manual'];

/** The four warnings spec 8.3 shows before every replacement, in order. */
export const REQUIRED_HARDLINK_WARNINGS: HardlinkWarning[] = [
  'editsChangeAll',
  'saveBreaksLink',
  'backupDuplicates',
  'freedAfterEmptying',
];

function known(key: string): key is MessageKey {
  return key in en;
}

/** Selector label of a policy. */
export function policyMessage(policy: KeepPolicy): Message {
  return { key: `duplicates.policy.${policy}` };
}

/** Explains what a policy keeps. */
export function policyHint(policy: KeepPolicy): Message {
  return { key: `duplicates.policyHint.${policy}` };
}

/** Why a group could not be planned. */
export function skipReasonMessage(reason: SkipReason): Message {
  return { key: `duplicates.skip.${reason}` };
}

/** Stage heading of the progress display. */
export function stageMessage(stage: DuplicateStage): Message {
  return { key: `duplicates.stage.${stage}` };
}

/** Fraction (0..1) of the current stage, by bytes when known and by files otherwise. */
export function stageFraction(p: DuplicateProgressSnapshot): number {
  const done = p.bytesTotal > 0 ? p.bytesDone : p.filesDone;
  const total = p.bytesTotal > 0 ? p.bytesTotal : p.filesTotal;
  if (total <= 0) return p.stage === 'done' ? 1 : 0;
  return Math.min(1, Math.max(0, done / total));
}

/** The request for `duplicatesPlan`: all groups, the policy and the manual picks. */
export function keepRequest(policy: KeepPolicy, manual: ReadonlyMap<number, number>): KeepRequest {
  return {
    policy,
    groups: null,
    manual: [...manual].map(([group, keep]) => ({ group, keep })),
  };
}

/** The `(keep, remove[])` batch a plan stands for, as sent to the preview commands. */
export function picksFromPlan(plan: KeepPlan): GroupPick[] {
  return plan.groups.map((g) => ({ group: g.group, keep: g.keep, remove: [...g.remove] }));
}

/** The planned entry of group `index`, if the group was planned. */
export function plannedGroup(plan: KeepPlan | null, index: number) {
  return plan?.groups.find((g) => g.group === index) ?? null;
}

/** Role of a file in the plan: kept, to be removed, or untouched (group not planned). */
export function fileRole(
  plan: KeepPlan | null,
  group: number,
  node: number,
): 'keep' | 'remove' | 'none' {
  const g = plannedGroup(plan, group);
  if (!g) return 'none';
  if (g.keep === node) return 'keep';
  return g.remove.includes(node) ? 'remove' : 'none';
}

/**
 * Whether the plan can be acted on at all. The backend refuses any batch that would leave a
 * group without a kept copy (and checks again at every step); this only keeps the buttons off
 * for an empty plan or a malformed one.
 */
export function planUsable(plan: KeepPlan | null): boolean {
  if (!plan || plan.groups.length === 0) return false;
  return plan.groups.every((g) => g.remove.length > 0 && !g.remove.includes(g.keep));
}

/** Hints shown next to a file: other names, alternate streams, hardlink count. */
export function fileHints(f: DuplicateFileRow): Message[] {
  const hints: Message[] = [];
  if (f.otherPaths.length > 0) {
    hints.push({ key: 'duplicates.hint.otherNames', params: { count: f.otherPaths.length } });
  }
  if (f.linkCount !== null && f.linkCount > 1 && f.otherPaths.length === 0) {
    hints.push({ key: 'duplicates.hint.linkedOutside', params: { count: f.linkCount } });
  }
  if (f.streamCount !== null && f.streamCount > 0) {
    hints.push({ key: 'duplicates.hint.streams', params: { count: f.streamCount } });
  }
  if (f.verdict === 'review') hints.push({ key: 'duplicates.hint.review' });
  return hints;
}

/** Translated message of a hardlink warning. */
export function hardlinkWarningMessage(w: HardlinkWarning): Message {
  return { key: `hardlink.warning.${w}` };
}

/** Warnings beyond the four required ones. */
export function extraHardlinkWarnings(summary: HardlinkSummary): HardlinkWarning[] {
  return summary.warnings.filter((w) => !REQUIRED_HARDLINK_WARNINGS.includes(w));
}

/** The reason text of an excluded pair, plus the denylist detail when there is one. */
export function hardlinkExcludedMessages(x: HardlinkExcluded): Message[] {
  const key = `hardlink.exclude.${x.reason}`;
  const out: Message[] = [
    known(key) ? { key } : { key: 'actions.unknownCode', params: { code: x.reason } },
  ];
  if (x.reason === 'denied' && x.deny) {
    const deny = `actions.deny.${x.deny}`;
    if (known(deny)) out.push({ key: deny });
  }
  return out;
}

/**
 * Whether Execute may be pressed for a hardlink preview. The backend checks the same things
 * (typed confirmation, sync-folder discovery) again.
 */
export function canExecuteHardlink(summary: HardlinkSummary, typed: string, ack: boolean): boolean {
  if (summary.items <= 0 || !ack) return false;
  if (summary.syncDiscoveryIncomplete && !summary.dryRun) return false;
  if (summary.bulk === null) return true;
  return typed.trim() === summary.bulk.expected;
}

/** Typed confirmation to send: only when the preview asks for one. */
export function hardlinkConfirmation(summary: HardlinkSummary, typed: string): string | null {
  return summary.bulk ? typed.trim() : null;
}

/** Reason text of a skipped hardlink item: a §8.3 refusal first, then the shared skip codes. */
export function hardlinkSkipMessage(reason: string): Message {
  for (const key of [`hardlink.refusal.${reason}`, `actions.skip.${reason}`]) {
    if (known(key)) return { key };
  }
  return { key: 'actions.unknownCode', params: { code: reason } };
}

/**
 * Description of what recovery found for one interrupted replacement. `reason` is the
 * message that fills the `{reason}` placeholder of an unresolved item (translate it first).
 */
export function recoveryMessage(state: { kind: string; reason?: string }): {
  message: Message;
  reason: Message | null;
} {
  if (state.kind === 'unresolved') {
    const reasonKey = `hardlink.recovery.reason.${state.reason ?? ''}`;
    return {
      message: { key: 'hardlink.recovery.unresolved' },
      reason: known(reasonKey)
        ? { key: reasonKey }
        : { key: 'actions.unknownCode', params: { code: state.reason ?? '' } },
    };
  }
  const key = `hardlink.recovery.${state.kind}`;
  return {
    message: known(key) ? { key } : { key: 'actions.unknownCode', params: { code: state.kind } },
    reason: null,
  };
}

/** Unresolved recovery reasons that are tried again (mirrors `RETRYABLE_REASONS` in ods-core). */
const RETRYABLE_RECOVERY = new Set([
  'volumeUnavailable',
  'observeFailed',
  'renameFailed',
  'unlinkFailed',
]);

/** The recovery left the item unresolved for a transient reason and will try again. */
export function recoveryRetryable(state: { kind: string; reason?: string }): boolean {
  return state.kind === 'unresolved' && RETRYABLE_RECOVERY.has(state.reason ?? '');
}

/** Share of `part` in `whole` as 0..1 (0 when `whole` is 0). */
export function share(part: number, whole: number): number {
  return whole > 0 ? Math.min(1, Math.max(0, part / whole)) : 0;
}
