import type { Verdict } from '../bindings/Verdict';
import { lastComponent, maskText, parentPath } from './mask';
import { MAX_QUESTION_LENGTH, countCodePoints, truncateCodePoints } from './query';

export type QuestionLang = 'en' | 'ja';

/** What the question is about. Only metadata: file contents are never read or sent. */
export interface AskItem {
  /** Full display path. */
  path: string;
  isDir: boolean;
  /** Logical size in bytes, when known. */
  sizeBytes?: number | null;
  verdict?: Verdict | null;
  /** The rule that matched, already in a human-readable form, when there is one. */
  reason?: string | null;
}

export interface QuestionOptions {
  lang: QuestionLang;
  /** Send only the last path component (no location). */
  fileNameOnly?: boolean;
  maxLength?: number;
}

interface Phrases {
  askFile: string;
  askFolder: string;
  name: string;
  location: string;
  size: string;
  verdict: string;
  rule: string;
  os: string;
  verdicts: Record<Verdict, string>;
}

const PHRASES: Record<QuestionLang, Phrases> = {
  en: {
    askFile: 'What is this file, and is it safe to delete it? Please keep the answer short.',
    askFolder: 'What is this folder, and is it safe to delete it? Please keep the answer short.',
    name: 'Name',
    location: 'Location',
    size: 'Size',
    verdict: 'Assessment by the disk cleanup tool',
    rule: 'Matched rule',
    os: 'OS',
    verdicts: {
      onlineOnlyCandidate: 'can be made online-only',
      safeToDelete: 'safe to delete',
      review: 'needs review',
      keep: 'keep',
      unclassified: 'not classified',
    },
  },
  ja: {
    askFile: 'このファイルは何ですか？削除しても問題ないか、簡潔に教えてください。',
    askFolder: 'このフォルダーは何ですか？削除しても問題ないか、簡潔に教えてください。',
    name: '名前',
    location: '場所',
    size: '容量',
    verdict: 'ディスク整理ツールの判定',
    rule: '該当したルール',
    os: 'OS',
    verdicts: {
      onlineOnlyCandidate: 'オンラインのみにできる',
      safeToDelete: '削除しても安全',
      review: '要確認',
      keep: '残す',
      unclassified: '未分類',
    },
  },
};

const UNITS = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];

/** 1024-based size with one decimal, e.g. "16.0 GB". */
export function formatSize(bytes: number): string {
  let value = Math.max(0, bytes);
  let unit = 0;
  while (value >= 1024 && unit < UNITS.length - 1) {
    value /= 1024;
    unit++;
  }
  return unit === 0 ? `${Math.round(value)} B` : `${value.toFixed(1)} ${UNITS[unit]}`;
}

/**
 * Shortens `text` to `max` code points by replacing the middle with an ellipsis. The start
 * (for a path: the drive and first folders) and the end (the last folders) are kept.
 */
export function shortenMiddle(text: string, max: number): string {
  const chars = Array.from(text);
  if (chars.length <= max) return text;
  if (max <= 1) return '…'.slice(0, max);
  const keep = max - 1;
  const head = Math.ceil(keep / 2);
  const tail = keep - head;
  return (
    chars.slice(0, head).join('') +
    '…' +
    (tail > 0 ? chars.slice(chars.length - tail).join('') : '')
  );
}

function compose(p: Phrases, item: AskItem, name: string, location: string | null): string {
  const lines = [item.isDir ? p.askFolder : p.askFile, ''];
  lines.push(`${p.name}: ${name}`);
  if (location) lines.push(`${p.location}: ${location}`);
  if (item.sizeBytes !== null && item.sizeBytes !== undefined) {
    lines.push(`${p.size}: ${formatSize(item.sizeBytes)}`);
  }
  if (item.verdict) lines.push(`${p.verdict}: ${p.verdicts[item.verdict]}`);
  if (item.reason) lines.push(`${p.rule}: ${item.reason}`);
  lines.push(`${p.os}: Windows`);
  return lines.join('\n');
}

/**
 * Builds the question shown to the user (who may edit it before sending). Personal information
 * is masked; with `fileNameOnly` the location is left out. If the text exceeds `maxLength`
 * code points the location is shortened in the middle; if that is not enough the text is cut,
 * keeping its start and the file name at the end.
 */
export function buildQuestion(item: AskItem, options: QuestionOptions): string {
  const max = options.maxLength ?? MAX_QUESTION_LENGTH;
  const p = PHRASES[options.lang];
  // Mask the whole path first: the user name may be the last component (C:\Users\<name>).
  const maskedPath = maskText(item.path);
  const name = lastComponent(maskedPath);
  const location = options.fileNameOnly ? null : parentPath(maskedPath);
  const reason = item.reason ? maskText(item.reason) : null;
  const masked: AskItem = { ...item, reason };

  let text = compose(p, masked, name, location);
  if (countCodePoints(text) <= max) return text;

  if (location) {
    const excess = countCodePoints(text) - max;
    const room = Math.max(8, countCodePoints(location) - excess);
    text = compose(p, masked, name, shortenMiddle(location, room));
    if (countCodePoints(text) <= max) return text;
  }
  return cutKeepingName(text, name, max);
}

/** Cuts `text` to `max` code points: the start, an ellipsis and the (shortened) name. */
export function cutKeepingName(text: string, name: string, max: number): string {
  if (countCodePoints(text) <= max) return text;
  const tailName = shortenMiddle(name, Math.max(8, Math.floor(max / 4)));
  const tail = `\n…\n${tailName}`;
  const headMax = Math.max(0, max - countCodePoints(tail));
  return truncateCodePoints(text, headMax) + tail;
}
