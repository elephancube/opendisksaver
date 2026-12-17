/*
 * Ported from askai-button (packages/core/src/query.ts), MIT License,
 * Copyright (c) 2026 Elephancube Inc. See THIRD_PARTY_NOTICES.md at the repository root.
 * Adapted for OpenDiskSaver: only the code-point helpers, the URL encoding and the length
 * check are kept; the https: check replaces the http(s) check.
 */

/** Provisional default. Each AI accepts a different length (real-machine check pending, spec 19). */
export const DEFAULT_MAX_URL_LENGTH = 8000;

/** Maximum question length in code points (spec 11). */
export const MAX_QUESTION_LENGTH = 2000;

/** Length in code points, so that an emoji counts as one character. */
export function countCodePoints(text: string): number {
  return Array.from(text).length;
}

export function truncateCodePoints(text: string, max: number): string {
  const chars = Array.from(text);
  return chars.length > max ? chars.slice(0, max).join('') : text;
}

/** Replaces unpaired surrogates, which `encodeURIComponent` refuses to encode. */
function toWellFormed(text: string): string {
  let out = '';
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i);
    if (c >= 0xd800 && c <= 0xdbff) {
      const next = text.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        out += text.charAt(i) + text.charAt(i + 1);
        i++;
      } else {
        out += '�';
      }
    } else {
      out += c >= 0xdc00 && c <= 0xdfff ? '�' : text.charAt(i);
    }
  }
  return out;
}

export function isHttpsUrl(href: string): boolean {
  try {
    return new URL(href).protocol === 'https:';
  } catch {
    return false;
  }
}

/** Puts the encoded query into a provider URL template. */
export function buildProviderUrl(urlTemplate: string, query: string): string {
  return urlTemplate.replace(/\{query\}/g, () => encodeURIComponent(toWellFormed(query)));
}

export function isTooLong(url: string, max: number = DEFAULT_MAX_URL_LENGTH): boolean {
  return url.length > max;
}

export interface OpenPlan {
  /** The URL to open; always https:. */
  url: string;
  /** The question did not fit into the URL: it is only on the clipboard, paste it. */
  pasteOnly: boolean;
}

/**
 * Decides what to open for `question`. When the full URL would be too long, the service is
 * opened with an empty query and the question has to be pasted from the clipboard.
 * Returns null if the template does not produce an https: URL.
 */
export function planOpen(
  urlTemplate: string,
  question: string,
  maxUrlLength: number = DEFAULT_MAX_URL_LENGTH,
): OpenPlan | null {
  const full = buildProviderUrl(urlTemplate, question);
  const pasteOnly = isTooLong(full, maxUrlLength);
  const url = pasteOnly ? buildProviderUrl(urlTemplate, '') : full;
  return isHttpsUrl(url) ? { url, pasteOnly } : null;
}
