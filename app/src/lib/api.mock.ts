import type { Api, VolumeInfo } from './api';

const GB = 1024 ** 3;

const volumes: VolumeInfo[] = [
  { id: 'C:', label: 'Windows', fsKind: 'NTFS', total: 476 * GB, free: 132 * GB, locked: false },
  { id: 'D:', label: 'Data', fsKind: 'ReFS', total: 931 * GB, free: 640 * GB, locked: true },
];

export const mockApi: Api = {
  listVolumes: () => Promise.resolve(volumes.map((v) => ({ ...v }))),
};
