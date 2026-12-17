import { Channel, invoke } from '@tauri-apps/api/core';
import type { AppInfo } from './bindings/AppInfo';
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
  getRuleFolders: (scanId, ruleId, offset, limit) =>
    invoke<Page<RuleFolder>>('get_rule_folders', { scanId, ruleId, offset, limit }),
  getSettings: () => invoke<SettingsView>('get_settings'),
  getDefaultSettings: () => invoke<SettingsView>('get_default_settings'),
  updateSettings: (settings) => invoke<SettingsView>('update_settings', { settings }),
};

/** `true` when running inside the Tauri webview (not a plain browser tab or a test). */
export function inTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

/** Active implementation: real inside Tauri, the mock in a browser (`vite dev`) and tests. */
export const api: Api = inTauri() ? tauriApi : mockApi;
