import type { Locale } from './i18n/core';

/** Longest target text shown in the nav before it is cut with an ellipsis. */
export const MAX_TARGET_CHARS = 24;

/**
 * Short local date and time such as `12/18 9:01` (month/day, 24-hour time). The numeric
 * form reads the same in both UI languages, so the date parts are taken directly instead of
 * from `Intl` (which pads the hour in English).
 */
export function formatStamp(_locale: Locale, ms: number): string {
  const d = new Date(ms);
  const mm = String(d.getMinutes()).padStart(2, '0');
  return `${d.getMonth() + 1}/${d.getDate()} ${d.getHours()}:${mm}`;
}

/** Cuts `text` to `max` characters (code points), marking the cut with an ellipsis. */
export function truncateTarget(text: string, max = MAX_TARGET_CHARS): string {
  const chars = [...text];
  return chars.length <= max ? text : `${chars.slice(0, max - 1).join('')}…`;
}
