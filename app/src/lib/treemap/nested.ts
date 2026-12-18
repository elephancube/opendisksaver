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

export type TileTheme = 'light' | 'dark';

/**
 * Categorical slots in a fixed order (validated reference palette: CVD-separated and above the
 * normal-vision floor for adjacent pairs). Each has a light-surface and a dark-surface step.
 */
const SLOTS = {
  cloud: ['#257de0', '#338ced'],
  document: ['#f47230', '#e76624'],
  media: ['#00b894', '#00a888'],
  archive: ['#f2a600', '#d28e05'],
  code: ['#ee7fac', '#e24d8b'],
  data: ['#008a17', '#0aac23'],
  binary: ['#6a4ce2', '#9887ef'],
  /** Neutral context colours: files of no known category, and folders drawn as leaves. */
  otherFile: ['#a7afb8', '#5d656e'],
  folder: ['#c9bfb2', '#6e655b'],
} as const satisfies Record<string, readonly [string, string]>;

/** Legend entries in display order (online-only shares the cloud colour plus hatching). */
export type TileKey = keyof typeof SLOTS | 'onlineOnly';
export const LEGEND: readonly TileKey[] = [
  'document', 'media', 'archive', 'code', 'binary', 'data', 'otherFile', 'folder', 'cloud', 'onlineOnly',
]; // prettier-ignore

/** Fill colour of a legend key. */
export function tileColor(key: TileKey, theme: TileTheme = 'light'): string {
  const slot = SLOTS[key === 'onlineOnly' ? 'cloud' : key];
  return slot[theme === 'dark' ? 1 : 0];
}

/** Colour of cloud files (both locally available and online-only; the latter is hatched). */
export const CLOUD_COLOR = SLOTS.cloud[0];

/** Fill for a laid-out file rect: cloud files share one colour, others go by extension. */
export function rectFileColor(
  r: Pick<LayoutRect, 'name' | 'cloud' | 'onlineOnly'>,
  theme: TileTheme = 'light',
): string {
  if (r.onlineOnly || r.cloud) return tileColor('cloud', theme);
  return fileColor(r.name, theme);
}

/** Share (0..1) of a rect's size that is cloud data. */
export function cloudRatio(r: Pick<LayoutRect, 'size' | 'cloudBytes'>): number {
  if (r.size <= 0 || r.cloudBytes <= 0) return 0;
  return Math.min(1, r.cloudBytes / r.size);
}

function parseColor(c: string): [number, number, number] {
  const m = /^rgb\((\d+), (\d+), (\d+)\)$/.exec(c);
  if (m) return [Number(m[1]), Number(m[2]), Number(m[3])];
  const n = parseInt(c.slice(1), 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}

/** Fill of a leaf directory: neutral, tinted toward the cloud colour by its cloud share. */
export function leafDirColor(
  r: Pick<LayoutRect, 'size' | 'cloudBytes'>,
  theme: TileTheme = 'light',
): string {
  const k = cloudRatio(r);
  const a = parseColor(tileColor('folder', theme));
  const b = parseColor(tileColor('cloud', theme));
  const m = a.map((v, i) => Math.round(v + (b[i]! - v) * k));
  return `rgb(${m[0]}, ${m[1]}, ${m[2]})`;
}

function luminance(c: string): number {
  const lin = parseColor(c).map((v) => {
    const s = v / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * lin[0]! + 0.7152 * lin[1]! + 0.0722 * lin[2]!;
}

/** Near-black or white, whichever has the higher contrast on `fill` (WCAG ratio). */
export function textOn(fill: string): string {
  const l = luminance(fill);
  const dark = (l + 0.05) / (luminance(TEXT_DARK) + 0.05);
  const light = 1.05 / (l + 0.05);
  return dark >= light ? TEXT_DARK : '#ffffff';
}
const TEXT_DARK = '#111418';

type Category = 'media' | 'archive' | 'code' | 'binary' | 'document' | 'data';
const CATEGORIES: Record<Category, string[]> = {
  media: ['jpg', 'jpeg', 'png', 'gif', 'bmp', 'webp', 'heic', 'mp4', 'mkv', 'avi', 'mov', 'wmv', 'mp3', 'wav', 'flac', 'aac'],
  archive: ['zip', '7z', 'rar', 'tar', 'gz', 'bz2', 'xz', 'iso', 'cab', 'wim', 'vhd', 'vhdx'],
  code: ['js', 'ts', 'rs', 'py', 'c', 'h', 'cpp', 'cs', 'java', 'go', 'json', 'xml', 'html', 'css', 'md', 'txt', 'log'],
  binary: ['exe', 'dll', 'sys', 'msi', 'lib', 'obj', 'pdb', 'node', 'so'],
  document: ['doc', 'docx', 'xls', 'xlsx', 'ppt', 'pptx', 'pdf', 'odt', 'csv'],
  data: ['db', 'sqlite', 'bak', 'dat', 'bin', 'pak', 'tmp', 'etl'],
}; // prettier-ignore

const CATEGORY_OF: Map<string, Category> = new Map();
(Object.entries(CATEGORIES) as [Category, string[]][]).forEach(([c, exts]) =>
  exts.forEach((e) => CATEGORY_OF.set(e, c)),
);

/** Legend key of a file name by extension category. */
export function fileCategory(name: string): TileKey {
  const dot = name.lastIndexOf('.');
  const ext = dot > 0 ? name.slice(dot + 1).toLowerCase() : '';
  return CATEGORY_OF.get(ext) ?? 'otherFile';
}

/** Deterministic colour for a file name by extension category. */
export function fileColor(name: string, theme: TileTheme = 'light'): string {
  return tileColor(fileCategory(name), theme);
}
