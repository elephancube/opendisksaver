// Nested (recursive) treemap layout on top of `squarify`. Pure; no DOM.
import type { TreemapKind } from '../bindings/TreemapKind';
import type { TreemapNode } from '../bindings/TreemapNode';
import { squarify, type Rect } from './squarify';

export interface NestedOptions {
  /** Height of the label strip of a directory frame. */
  header?: number;
  /** Gap between a frame's edge and its children (and between siblings, split in half). */
  pad?: number;
  /** Rects thinner than this (either side) are not emitted. */
  minSide?: number;
}

export interface LayoutRect extends Rect {
  /** 1 for direct children of the laid-out root. */
  depth: number;
  /** Node id; null for the "other" block. */
  id: number | null;
  kind: TreemapKind;
  /** Raw node name (empty for "other"; the view localizes it). */
  name: string;
  size: number;
  otherCount: number | null;
  cloud: boolean;
  onlineOnly: boolean;
  /** Cloud bytes below this rect (see `TreemapNode.cloudBytes`). */
  cloudBytes: number;
  /** True when children were laid out inside this rect. */
  framed: boolean;
}

const DEFAULTS: Required<NestedOptions> = { header: 16, pad: 2, minSide: 3 };

/** Lays out the children of `root` into `rect`; parents precede their descendants. */
export function layoutNested(
  root: TreemapNode,
  rect: Rect,
  options: NestedOptions = {},
): LayoutRect[] {
  const o = { ...DEFAULTS, ...options };
  const out: LayoutRect[] = [];
  place(root, rect, 1, o, out);
  return out;
}

function place(
  parent: TreemapNode,
  rect: Rect,
  depth: number,
  o: Required<NestedOptions>,
  out: LayoutRect[],
): void {
  const placed = squarify(
    parent.children.map((c) => ({ value: c.size, data: c })),
    rect,
    { padding: o.pad / 2 },
  );
  for (const p of placed) {
    if (p.w < o.minSide || p.h < o.minSide) continue;
    const node = p.data;
    const r: Rect = { x: p.x, y: p.y, w: p.w, h: p.h };
    const inner: Rect = {
      x: r.x + o.pad,
      y: r.y + o.header,
      w: r.w - 2 * o.pad,
      h: r.h - o.header - o.pad,
    };
    const framed =
      node.kind === 'dir' &&
      node.children.length > 0 &&
      inner.w >= o.minSide * 2 &&
      inner.h >= o.minSide * 2;
    out.push({
      ...r,
      depth,
      id: node.id,
      kind: node.kind,
      name: node.name,
      size: node.size,
      otherCount: node.otherCount,
      cloud: node.cloud,
      onlineOnly: node.onlineOnly,
      cloudBytes: Number(node.cloudBytes),
      framed,
    });
    if (framed) place(node, inner, depth + 1, o, out);
  }
}

/** Topmost-deepest rect containing the point (later entries are deeper/on top). */
export function hitTest(rects: readonly LayoutRect[], x: number, y: number): LayoutRect | null {
  for (let i = rects.length - 1; i >= 0; i--) {
    const r = rects[i];
    if (x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h) return r;
  }
  return null;
}

/** Colour of cloud placeholders that are still online-only (not occupying local data). */
export const ONLINE_ONLY_COLOR = '#0072b2';
/** Colour of cloud placeholders that are available locally. */
export const CLOUD_COLOR = '#56b4e9';

/** Fill for a laid-out file rect: cloud files get distinct colours, others by extension. */
export function rectFileColor(r: Pick<LayoutRect, 'name' | 'cloud' | 'onlineOnly'>): string {
  if (r.onlineOnly) return ONLINE_ONLY_COLOR;
  if (r.cloud) return CLOUD_COLOR;
  return fileColor(r.name);
}

/** Neutral fill of directories drawn as leaves (distinct from frames and the hatched "other"). */
export const LEAF_DIR_COLOR = '#8c7f70';

/** Share (0..1) of a rect's size that is cloud data. */
export function cloudRatio(r: Pick<LayoutRect, 'size' | 'cloudBytes'>): number {
  if (r.size <= 0 || r.cloudBytes <= 0) return 0;
  return Math.min(1, r.cloudBytes / r.size);
}

function hexToRgb(hex: string): [number, number, number] {
  const n = parseInt(hex.slice(1), 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}

/** Fill of a leaf directory: neutral, tinted toward the cloud colour by its cloud share. */
export function leafDirColor(r: Pick<LayoutRect, 'size' | 'cloudBytes'>): string {
  const k = cloudRatio(r);
  const a = hexToRgb(LEAF_DIR_COLOR);
  const b = hexToRgb(CLOUD_COLOR);
  const m = a.map((v, i) => Math.round(v + (b[i]! - v) * k));
  return `rgb(${m[0]}, ${m[1]}, ${m[2]})`;
}

const PALETTE = [
  '#4e79a7', '#f28e2b', '#59a14f', '#b07aa1', '#76b7b2', '#edc948', '#9c755f', '#e15759',
]; // prettier-ignore

const CATEGORIES: Record<string, string[]> = {
  media: ['jpg', 'jpeg', 'png', 'gif', 'bmp', 'webp', 'heic', 'mp4', 'mkv', 'avi', 'mov', 'wmv', 'mp3', 'wav', 'flac', 'aac'],
  archive: ['zip', '7z', 'rar', 'tar', 'gz', 'bz2', 'xz', 'iso', 'cab', 'wim', 'vhd', 'vhdx'],
  code: ['js', 'ts', 'rs', 'py', 'c', 'h', 'cpp', 'cs', 'java', 'go', 'json', 'xml', 'html', 'css', 'md', 'txt', 'log'],
  binary: ['exe', 'dll', 'sys', 'msi', 'lib', 'obj', 'pdb', 'node', 'so'],
  document: ['doc', 'docx', 'xls', 'xlsx', 'ppt', 'pptx', 'pdf', 'odt', 'csv'],
  data: ['db', 'sqlite', 'bak', 'dat', 'bin', 'pak', 'tmp', 'etl'],
}; // prettier-ignore

const CATEGORY_INDEX: Map<string, number> = new Map();
Object.values(CATEGORIES).forEach((exts, i) => exts.forEach((e) => CATEGORY_INDEX.set(e, i)));

/** Deterministic colour for a file name by extension category (Okabe-Ito-like, colourblind-safe). */
export function fileColor(name: string): string {
  const dot = name.lastIndexOf('.');
  const ext = dot > 0 ? name.slice(dot + 1).toLowerCase() : '';
  const idx = CATEGORY_INDEX.get(ext);
  if (idx !== undefined) return PALETTE[idx];
  return PALETTE[7];
}
