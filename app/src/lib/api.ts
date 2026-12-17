import { Channel, invoke } from '@tauri-apps/api/core';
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
  getVerdictSummary: (scanId) => invoke<VerdictSummary>('get_verdict_summary', { scanId }),
  getRuleGroups: (scanId) => invoke<RuleGroup[]>('get_rule_groups', { scanId }),
  getCloudCaches: () => invoke<CloudCaches>('get_cloud_caches'),
  getRuleFolders: (scanId, ruleId, offset, limit) =>
    invoke<Page<RuleFolder>>('get_rule_folders', { scanId, ruleId, offset, limit }),
  getSettings: () => invoke<SettingsView>('get_settings'),
  getDefaultSettings: () => invoke<SettingsView>('get_default_settings'),
  updateSettings: (settings) => invoke<SettingsView>('update_settings', { settings }),
  historyStartupReport: () => invoke<StartupReport>('history_startup_report'),
  historyAcknowledge: (ids) => invoke<void>('history_acknowledge', { ids }),
  historyList: (offset, limit) => invoke<Page<OperationSummary>>('history_list', { offset, limit }),
  historyItems: (opId, offset, limit) =>
    invoke<Page<HistoryItemRow>>('history_items', { opId, offset, limit }),
  historyExportCsv: (opId) => invoke<string>('history_export_csv', { opId }),
  historyRestore: (opId, itemIds) => invoke<RestoreReport>('history_restore', { opId, itemIds }),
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
};

/** `true` when running inside the Tauri webview (not a plain browser tab or a test). */
export function inTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

/** Active implementation: real inside Tauri, the mock in a browser (`vite dev`) and tests. */
export const api: Api = inTauri() ? tauriApi : mockApi;
