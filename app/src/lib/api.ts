import { mockApi } from './api.mock';

/** Replace with ts-rs generated types once the Rust commands exist (M1-10). */
export interface VolumeInfo {
  id: string;
  label: string;
  fsKind: string;
  total: number;
  free: number;
  locked: boolean;
}

export interface Api {
  listVolumes(): Promise<VolumeInfo[]>;
}

/** Active implementation; M1-10 swaps in the Tauri `invoke`-based one. */
export const api: Api = mockApi;
