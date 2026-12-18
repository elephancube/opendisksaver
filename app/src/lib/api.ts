import { Channel, invoke } from '@tauri-apps/api/core';
import { openUrl } from '@tauri-apps/plugin-opener';
import type { AppInfo } from './bindings/AppInfo';
import type { CloudCaches } from './bindings/CloudCaches';
import type { Crumb } from './bindings/Crumb';
import type { NodeDetails } from './bindings/NodeDetails';
import type { NodeRow } from './bindings/NodeRow';
import type { Page } from './bindings/Page';
import type { ProgressEvent } from './bindings/ProgressEvent';
import type { RuleFolder } from './bindings/RuleFolder';
import type { RuleGroup } from './bindings/RuleGroup';
import type { ScanId } from './bindings/ScanId';
import type { Settings } from './bindings/Settings';
import type { SettingsView } from './bindings/SettingsView';
import type { SizeMode } from './bindings/SizeMode';
import type { SortKey } from './bindings/SortKey';
import type { TreemapNode } from './bindings/TreemapNode';
import type { Verdict } from './bindings/Verdict';
import type { VerdictSummary } from './bindings/VerdictSummary';
import type { VolumeEntry } from './bindings/VolumeEntry';
import type { HistoryItemRow } from './bindings/HistoryItemRow';
import type { OperationId } from './bindings/OperationId';
import type { OperationSummary } from './bindings/OperationSummary';
import type { RestoreReport } from './bindings/RestoreReport';
import type { StartupReport } from './bindings/StartupReport';
import type { ActionEvent } from './bindings/ActionEvent';
import type { Excluded } from './bindings/Excluded';
import type { ItemResult } from './bindings/ItemResult';
import type { PreviewFilter } from './bindings/PreviewFilter';
import type { PreviewHandle } from './bindings/PreviewHandle';
import type { PreviewRow } from './bindings/PreviewRow';
import type { ResultFilter } from './bindings/ResultFilter';
import type { Selection } from './bindings/Selection';
import type { FollowUpFilter } from './bindings/FollowUpFilter';
import type { FollowUpRow } from './bindings/FollowUpRow';
import type { OnlineOnlyRow } from './bindings/OnlineOnlyRow';
import type { RepinReport } from './bindings/RepinReport';
import type { UnpinEvent } from './bindings/UnpinEvent';
import type { UnpinPreviewHandle } from './bindings/UnpinPreviewHandle';
import type { DuplicateEvent } from './bindings/DuplicateEvent';
import type { DuplicateFileRow } from './bindings/DuplicateFileRow';
import type { DuplicateGroupRow } from './bindings/DuplicateGroupRow';
import type { DuplicateSummary } from './bindings/DuplicateSummary';
import type { GroupPick } from './bindings/GroupPick';
import type { HardlinkExcluded } from './bindings/HardlinkExcluded';
import type { HardlinkPreviewHandle } from './bindings/HardlinkPreviewHandle';
import type { HardlinkRecoveryResult } from './bindings/HardlinkRecoveryResult';
import type { HardlinkRow } from './bindings/HardlinkRow';
import type { HardlinkSelection } from './bindings/HardlinkSelection';
import type { HardlinkUndoReport } from './bindings/HardlinkUndoReport';
import type { KeepPlan } from './bindings/KeepPlan';
import type { KeepRequest } from './bindings/KeepRequest';
import { mockApi } from './api.mock';

export type {
  AppInfo,
  Crumb,
  NodeDetails,
  NodeRow,
  Page,
  ProgressEvent,
  RuleFolder,
  RuleGroup,
  ScanId,
  Settings,
  SettingsView,
  SizeMode,
  SortKey,
  TreemapNode,
  Verdict,
  VerdictSummary,
  VolumeEntry,
};
export type { VolumeInfo } from './bindings/VolumeInfo';
export type { ErrorPayload } from './bindings/ErrorPayload';
export type { HistoryItemRow, OperationId, OperationSummary, RestoreReport, StartupReport };
export type { ActionKind } from './bindings/ActionKind';
export type { IncompleteOperation } from './bindings/IncompleteOperation';
export type { Outcome } from './bindings/Outcome';
export type { RestoreItemResult } from './bindings/RestoreItemResult';
export type { RestoreStatus } from './bindings/RestoreStatus';
export type {
  ActionEvent,
  Excluded,
  ItemResult,
  PreviewFilter,
  PreviewHandle,
  PreviewRow,
  ResultFilter,
  Selection,
};
export type { ExecutionSummary } from './bindings/ExecutionSummary';
export type { ExecProgress } from './bindings/ExecProgress';
export type { PreviewSummary } from './bindings/PreviewSummary';
export type { PreviewWarning } from './bindings/PreviewWarning';
export type { NotRecyclableReason } from './bindings/NotRecyclableReason';
export type { VolumeBin } from './bindings/VolumeBin';
export type { SyncRootSource } from './bindings/SyncRootSource';
export type { CloudCaches } from './bindings/CloudCaches';
export type { SyncRootSummary } from './bindings/SyncRootSummary';
export type { FollowUpFilter, FollowUpRow, OnlineOnlyRow, RepinReport, UnpinEvent };
export type { ExcludeReason } from './bindings/ExcludeReason';
export type { UnpinPreviewHandle };
export type { OnlineOnlySummary } from './bindings/OnlineOnlySummary';
export type { FollowUpProgress } from './bindings/FollowUpProgress';
export type { DehydrationStatus } from './bindings/DehydrationStatus';
export type { RepinItemResult } from './bindings/RepinItemResult';
export type { RepinStatus } from './bindings/RepinStatus';
export type { PinState } from './bindings/PinState';
export type {
  DuplicateEvent,
  DuplicateFileRow,
  DuplicateGroupRow,
  DuplicateSummary,
  GroupPick,
  HardlinkExcluded,
  HardlinkPreviewHandle,
  HardlinkRecoveryResult,
  HardlinkRow,
  HardlinkSelection,
  HardlinkUndoReport,
  KeepPlan,
  KeepRequest,
};
export type { DuplicateExclusion } from './bindings/DuplicateExclusion';
export type { DuplicateProgressSnapshot } from './bindings/DuplicateProgressSnapshot';
export type { DuplicateStage } from './bindings/DuplicateStage';
export type { ExclusionCount } from './bindings/ExclusionCount';
export type { HardlinkExclude } from './bindings/HardlinkExclude';
export type { HardlinkExcludeCount } from './bindings/HardlinkExcludeCount';
export type { HardlinkGroup } from './bindings/HardlinkGroup';
export type { HardlinkSummary } from './bindings/HardlinkSummary';
export type { HardlinkUndoItem } from './bindings/HardlinkUndoItem';
export type { HardlinkUndoStatus } from './bindings/HardlinkUndoStatus';
export type { HardlinkWarning } from './bindings/HardlinkWarning';
export type { KeepPlanSummary } from './bindings/KeepPlanSummary';
export type { KeepPolicy } from './bindings/KeepPolicy';
export type { ManualKeep } from './bindings/ManualKeep';
export type { PlannedGroup } from './bindings/PlannedGroup';
export type { RecoveryState } from './bindings/RecoveryState';
export type { SkipReason } from './bindings/SkipReason';
export type { SkippedGroup } from './bindings/SkippedGroup';
export type { BulkConfirmation } from './bindings/BulkConfirmation';

/**
 * Backend API. Rejections are `{ code, params }` objects (see `errors.ts`); `scan.stale`
 * means the scan id is no longer the latest scan and the UI must start over.
 */
export interface Api {
  appInfo(): Promise<AppInfo>;
  listVolumes(): Promise<VolumeEntry[]>;
  /**
   * Starts a scan; `onProgress` receives progress and exactly one final event. `fast` asks for
   * the administrator MFT scan; if it cannot run, a `fallback` event precedes the final event
   * and the standard scan runs instead.
   */
  scanStart(
    volumeMountPath: string,
    fast: boolean,
    onProgress: (event: ProgressEvent) => void,
  ): Promise<ScanId>;
  scanCancel(): Promise<void>;
  getChildren(
    scanId: ScanId,
    node: number,
    mode: SizeMode,
    sort: SortKey,
    offset: number,
    limit: number,
  ): Promise<Page<NodeRow>>;
  getTreemap(
    scanId: ScanId,
    node: number,
    mode: SizeMode,
    maxDepth: number,
    maxItems: number,
  ): Promise<TreemapNode>;
  getNode(scanId: ScanId, node: number): Promise<NodeDetails>;
  getBreadcrumbs(scanId: ScanId, node: number): Promise<Crumb[]>;
  /** Opens a folder in Explorer, or selects a file in its parent folder (path resolved in Rust). */
  revealInExplorer(scanId: ScanId, node: number): Promise<void>;
  /** Same for a history item; the journal path is resolved in Rust (missing: nearest parent). */
  historyReveal(opId: OperationId, index: number): Promise<void>;
  /** Verdict totals of a completed scan; rejects with `verdicts.unavailable` if not classified. */
  getVerdictSummary(scanId: ScanId): Promise<VerdictSummary>;
  /** Rules that decided files in the scan, largest first. */
  getRuleGroups(scanId: ScanId): Promise<RuleGroup[]>;
  /** Cloud caches outside sync folders (Google Drive streaming), information only. */
  getCloudCaches(): Promise<CloudCaches>;
  /** A page of the folders where `ruleId` decided files, largest first. */
  getRuleFolders(
    scanId: ScanId,
    ruleId: string,
    offset: number,
    limit: number,
  ): Promise<Page<RuleFolder>>;
  getSettings(): Promise<SettingsView>;
  getDefaultSettings(): Promise<SettingsView>;
  /** Validates (clamps) and saves; resolves with the stored values. */
  updateSettings(settings: Settings): Promise<SettingsView>;
  /**
   * Opens an https: URL in the default browser ("Ask AI"). The capability allows https only;
   * other schemes are rejected here as well.
   */
  openExternalUrl(url: string): Promise<void>;
  /** Opens the project page (a fixed URL held by the backend) in the default browser. */
  openProjectPage(): Promise<void>;
  /** Operations of earlier launches interrupted by an abnormal termination (not yet shown). */
  historyStartupReport(): Promise<StartupReport>;
  /** Marks interrupted operations as shown so they are not reported again. */
  historyAcknowledge(ids: OperationId[]): Promise<void>;
  /** Journal operations, newest first. */
  historyList(offset: number, limit: number): Promise<Page<OperationSummary>>;
  /** A page of one operation's items. */
  historyItems(opId: OperationId, offset: number, limit: number): Promise<Page<HistoryItemRow>>;
  /** Writes one operation (or all with `null`) as CSV to Downloads; resolves with the path. */
  historyExportCsv(opId: OperationId | null): Promise<string>;
  /** Undo: restores items (`null`: all restorable) of `opId` from the Recycle Bin. */
  historyRestore(opId: OperationId, itemIds: number[] | null): Promise<RestoreReport>;
  /**
   * Undo of "make online-only": pins items (`null`: all repinnable) of `opId` again with their
   * previous state. Restoring `pinned` downloads the file again (ask the user first).
   */
  /**
   * Undo of "make online-only". `confirmDownloads` must be `true` when an item would be
   * restored to "always keep on this device" (downloaded again); the user confirms that first.
   */
  historyRepin(
    opId: OperationId,
    itemIds: number[] | null,
    confirmDownloads: boolean,
  ): Promise<RepinReport>;
  /** Recycle Bin action: computes the preview of a selection (kept in the backend). */
  actionPreview(scanId: ScanId, selection: Selection): Promise<PreviewHandle>;
  /** A page of a preview's accepted items. */
  actionPreviewItems(
    previewId: number,
    filter: PreviewFilter,
    offset: number,
    limit: number,
  ): Promise<Page<PreviewRow>>;
  /** A page of a preview's excluded selections. */
  actionPreviewExcluded(previewId: number, offset: number, limit: number): Promise<Page<Excluded>>;
  /**
   * Executes a preview (at most once). Resolves when the confirmations were accepted and the
   * run started; `onEvent` receives progress and exactly one `finished` / `failed` event.
   */
  actionExecute(
    previewId: number,
    typedConfirmation: string | null,
    permanentDelete: boolean,
    onEvent: (event: ActionEvent) => void,
  ): Promise<void>;
  /** Requests cancellation of the running execution. */
  actionCancel(): Promise<void>;
  /** A page of the item results of a finished execution. */
  actionResultItems(
    previewId: number,
    filter: ResultFilter,
    offset: number,
    limit: number,
  ): Promise<Page<ItemResult>>;
  /**
   * "Make online-only": computes the preview of a selection (online-only candidates and
   * folders in supported sync folders). Pinned files only with `allowPinned`; with `minAgeDays` only files not used for that
   * many days.
   */
  unpinPreview(
    scanId: ScanId,
    selection: Selection,
    allowPinned: boolean,
    minAgeDays: number | null,
  ): Promise<UnpinPreviewHandle>;
  /** A page of the files of a "make online-only" preview. */
  unpinPreviewItems(previewId: number, offset: number, limit: number): Promise<Page<OnlineOnlyRow>>;
  /** A page of the excluded selections of a "make online-only" preview. */
  unpinPreviewExcluded(previewId: number, offset: number, limit: number): Promise<Page<Excluded>>;
  /**
   * Executes a "make online-only" preview (at most once). `onEvent` receives progress, one
   * `finished` / `failed` event and then, for a real run, `followUp` events until one is
   * `finished`.
   */
  unpinExecute(
    previewId: number,
    typedConfirmation: string | null,
    onEvent: (event: UnpinEvent) => void,
  ): Promise<void>;
  /** Requests cancellation of the running "make online-only" execution. */
  unpinCancel(): Promise<void>;
  /** A page of the item results of a finished "make online-only" execution. */
  unpinResultItems(
    previewId: number,
    filter: ResultFilter,
    offset: number,
    limit: number,
  ): Promise<Page<ItemResult>>;
  /** A page of the followed files with their current state. */
  unpinFollowUpItems(
    previewId: number,
    filter: FollowUpFilter,
    offset: number,
    limit: number,
  ): Promise<Page<FollowUpRow>>;
  /** Stops following an execution's files. */
  unpinFollowUpCancel(previewId: number): Promise<void>;
  /**
   * Starts duplicate detection (reads files; never cloud placeholders). Resolves once it
   * started; `onEvent` receives progress and exactly one `finished` / `cancelled` / `failed`.
   */
  duplicatesStart(scanId: ScanId, onEvent: (event: DuplicateEvent) => void): Promise<void>;
  /** Cancels a running detection. */
  duplicatesCancel(): Promise<void>;
  /** Totals of the latest detection of the scan (`duplicates.stale` if there is none). */
  duplicatesSummary(scanId: ScanId): Promise<DuplicateSummary>;
  /** A page of duplicate groups, largest reclaimable first. */
  duplicatesGroups(scanId: ScanId, offset: number, limit: number): Promise<Page<DuplicateGroupRow>>;
  /** A page of the copies in one group. */
  duplicatesGroupFiles(
    scanId: ScanId,
    group: number,
    offset: number,
    limit: number,
  ): Promise<Page<DuplicateFileRow>>;
  /** Which copy of each group stays under a policy: `(keep, remove[])` pairs. */
  duplicatesPlan(scanId: ScanId, request: KeepRequest): Promise<KeepPlan>;
  /**
   * Recycle Bin preview of the files to remove in `picks`. The backend rejects a batch that
   * would remove every copy of a group. Continue with the `action*` commands.
   */
  duplicatesRecyclePreview(scanId: ScanId, picks: GroupPick[]): Promise<PreviewHandle>;
  /** Hardlink replacement preview of `picks` (same rejection). Continue with `hardlink*`. */
  duplicatesHardlinkPreview(scanId: ScanId, picks: GroupPick[]): Promise<HardlinkPreviewHandle>;
  /** Hardlink replacement preview of an explicit selection (pairs picked elsewhere). */
  hardlinkPreview(scanId: ScanId, selection: HardlinkSelection): Promise<HardlinkPreviewHandle>;
  /** A page of the pairs a hardlink preview replaces. */
  hardlinkPreviewItems(
    previewId: number,
    offset: number,
    limit: number,
  ): Promise<Page<HardlinkRow>>;
  /** A page of the pairs a hardlink preview leaves out, with the reasons. */
  hardlinkPreviewExcluded(
    previewId: number,
    offset: number,
    limit: number,
  ): Promise<Page<HardlinkExcluded>>;
  /**
   * Executes a hardlink preview (at most once). Resolves when the confirmation was accepted
   * and the run started; `onEvent` receives progress and one `finished` / `failed` event.
   */
  hardlinkExecute(
    previewId: number,
    typedConfirmation: string | null,
    onEvent: (event: ActionEvent) => void,
  ): Promise<void>;
  /** Requests cancellation of the running hardlink execution (between pairs). */
  hardlinkCancel(): Promise<void>;
  /** A page of the item results of a finished hardlink execution. */
  hardlinkResultItems(
    previewId: number,
    filter: ResultFilter,
    offset: number,
    limit: number,
  ): Promise<Page<ItemResult>>;
  /**
   * Undo of hardlink replacement: makes the replaced files of `opId` independent again
   * (`null`: all undoable items). The original file comes back from the Recycle Bin.
   */
  historyHardlinkUndo(opId: OperationId, itemIds: number[] | null): Promise<HardlinkUndoReport>;
  /** Resolves interrupted hardlink replacements and undos now; returns what was done. */
  hardlinkRecover(): Promise<HardlinkRecoveryResult[]>;
}

/** Implementation backed by the Tauri commands. */
export const tauriApi: Api = {
  appInfo: () => invoke<AppInfo>('app_info'),
  listVolumes: () => invoke<VolumeEntry[]>('list_volumes'),
  scanStart(volumeMountPath, fast, onProgress) {
    const channel = new Channel<ProgressEvent>();
    channel.onmessage = onProgress;
    return invoke<ScanId>('scan_start', { volumeMountPath, fast, onProgress: channel });
  },
  scanCancel: () => invoke<void>('scan_cancel'),
  getChildren: (scanId, node, mode, sort, offset, limit) =>
    invoke<Page<NodeRow>>('get_children', { scanId, node, mode, sort, offset, limit }),
  getTreemap: (scanId, node, mode, maxDepth, maxItems) =>
    invoke<TreemapNode>('get_treemap', { scanId, node, mode, maxDepth, maxItems }),
  getNode: (scanId, node) => invoke<NodeDetails>('get_node', { scanId, node }),
  getBreadcrumbs: (scanId, node) => invoke<Crumb[]>('get_breadcrumbs', { scanId, node }),
  revealInExplorer: (scanId, node) => invoke<void>('reveal_in_explorer', { scanId, node }),
  historyReveal: (opId, index) => invoke<void>('history_reveal', { opId, index }),
  getVerdictSummary: (scanId) => invoke<VerdictSummary>('get_verdict_summary', { scanId }),
  getRuleGroups: (scanId) => invoke<RuleGroup[]>('get_rule_groups', { scanId }),
  getCloudCaches: () => invoke<CloudCaches>('get_cloud_caches'),
  getRuleFolders: (scanId, ruleId, offset, limit) =>
    invoke<Page<RuleFolder>>('get_rule_folders', { scanId, ruleId, offset, limit }),
  getSettings: () => invoke<SettingsView>('get_settings'),
  getDefaultSettings: () => invoke<SettingsView>('get_default_settings'),
  updateSettings: (settings) => invoke<SettingsView>('update_settings', { settings }),
  openExternalUrl: (url) => {
    if (!/^https:\/\//i.test(url))
      return Promise.reject(new Error('only https URLs can be opened'));
    return openUrl(url);
  },
  openProjectPage: () => invoke<void>('open_project_page'),
  historyStartupReport: () => invoke<StartupReport>('history_startup_report'),
  historyAcknowledge: (ids) => invoke<void>('history_acknowledge', { ids }),
  historyList: (offset, limit) => invoke<Page<OperationSummary>>('history_list', { offset, limit }),
  historyItems: (opId, offset, limit) =>
    invoke<Page<HistoryItemRow>>('history_items', { opId, offset, limit }),
  historyExportCsv: (opId) => invoke<string>('history_export_csv', { opId }),
  historyRestore: (opId, itemIds) => invoke<RestoreReport>('history_restore', { opId, itemIds }),
  historyRepin: (opId, itemIds, confirmDownloads) =>
    invoke<RepinReport>('history_repin', { opId, itemIds, confirmDownloads }),
  actionPreview: (scanId, selection) =>
    invoke<PreviewHandle>('action_preview', { scanId, selection }),
  actionPreviewItems: (previewId, filter, offset, limit) =>
    invoke<Page<PreviewRow>>('action_preview_items', { previewId, filter, offset, limit }),
  actionPreviewExcluded: (previewId, offset, limit) =>
    invoke<Page<Excluded>>('action_preview_excluded', { previewId, offset, limit }),
  actionExecute(previewId, typedConfirmation, permanentDelete, onEvent) {
    const channel = new Channel<ActionEvent>();
    channel.onmessage = onEvent;
    return invoke<void>('action_execute', {
      previewId,
      typedConfirmation,
      permanentDelete,
      onEvent: channel,
    });
  },
  actionCancel: () => invoke<void>('action_cancel'),
  actionResultItems: (previewId, filter, offset, limit) =>
    invoke<Page<ItemResult>>('action_result_items', { previewId, filter, offset, limit }),
  unpinPreview: (scanId, selection, allowPinned, minAgeDays) =>
    invoke<UnpinPreviewHandle>('unpin_preview', { scanId, selection, allowPinned, minAgeDays }),
  unpinPreviewItems: (previewId, offset, limit) =>
    invoke<Page<OnlineOnlyRow>>('unpin_preview_items', { previewId, offset, limit }),
  unpinPreviewExcluded: (previewId, offset, limit) =>
    invoke<Page<Excluded>>('unpin_preview_excluded', { previewId, offset, limit }),
  unpinExecute(previewId, typedConfirmation, onEvent) {
    const channel = new Channel<UnpinEvent>();
    channel.onmessage = onEvent;
    return invoke<void>('unpin_execute', { previewId, typedConfirmation, onEvent: channel });
  },
  unpinCancel: () => invoke<void>('unpin_cancel'),
  unpinResultItems: (previewId, filter, offset, limit) =>
    invoke<Page<ItemResult>>('unpin_result_items', { previewId, filter, offset, limit }),
  unpinFollowUpItems: (previewId, filter, offset, limit) =>
    invoke<Page<FollowUpRow>>('unpin_follow_up_items', { previewId, filter, offset, limit }),
  unpinFollowUpCancel: (previewId) => invoke<void>('unpin_follow_up_cancel', { previewId }),
  duplicatesStart(scanId, onEvent) {
    const channel = new Channel<DuplicateEvent>();
    channel.onmessage = onEvent;
    return invoke<void>('duplicates_start', { scanId, onEvent: channel });
  },
  duplicatesCancel: () => invoke<void>('duplicates_cancel'),
  duplicatesSummary: (scanId) => invoke<DuplicateSummary>('duplicates_summary', { scanId }),
  duplicatesGroups: (scanId, offset, limit) =>
    invoke<Page<DuplicateGroupRow>>('duplicates_groups', { scanId, offset, limit }),
  duplicatesGroupFiles: (scanId, group, offset, limit) =>
    invoke<Page<DuplicateFileRow>>('duplicates_group_files', { scanId, group, offset, limit }),
  duplicatesPlan: (scanId, request) => invoke<KeepPlan>('duplicates_plan', { scanId, request }),
  duplicatesRecyclePreview: (scanId, picks) =>
    invoke<PreviewHandle>('duplicates_recycle_preview', { scanId, picks }),
  duplicatesHardlinkPreview: (scanId, picks) =>
    invoke<HardlinkPreviewHandle>('duplicates_hardlink_preview', { scanId, picks }),
  hardlinkPreview: (scanId, selection) =>
    invoke<HardlinkPreviewHandle>('hardlink_preview', { scanId, selection }),
  hardlinkPreviewItems: (previewId, offset, limit) =>
    invoke<Page<HardlinkRow>>('hardlink_preview_items', { previewId, offset, limit }),
  hardlinkPreviewExcluded: (previewId, offset, limit) =>
    invoke<Page<HardlinkExcluded>>('hardlink_preview_excluded', { previewId, offset, limit }),
  hardlinkExecute(previewId, typedConfirmation, onEvent) {
    const channel = new Channel<ActionEvent>();
    channel.onmessage = onEvent;
    return invoke<void>('hardlink_execute', { previewId, typedConfirmation, onEvent: channel });
  },
  hardlinkCancel: () => invoke<void>('hardlink_cancel'),
  hardlinkResultItems: (previewId, filter, offset, limit) =>
    invoke<Page<ItemResult>>('hardlink_result_items', { previewId, filter, offset, limit }),
  historyHardlinkUndo: (opId, itemIds) =>
    invoke<HardlinkUndoReport>('history_hardlink_undo', { opId, itemIds }),
  hardlinkRecover: () => invoke<HardlinkRecoveryResult[]>('hardlink_recover'),
};

/** `true` when running inside the Tauri webview (not a plain browser tab or a test). */
export function inTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

/** Active implementation: real inside Tauri, the mock in a browser (`vite dev`) and tests. */
export const api: Api = inTauri() ? tauriApi : mockApi;
