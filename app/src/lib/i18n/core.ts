import en from './locales/en.json';
import ja from './locales/ja.json';

export type Locale = 'en' | 'ja';
export type MessageKey = keyof typeof en;
export type Params = Record<string, string | number>;

/** Base keys that have `.one` / `.other` plural variants (e.g. `demo.itemCount`). */
export type PluralKey = MessageKey extends infer K
  ? K extends `${infer B}.other`
    ? B
    : never
  : never;

export const LOCALES: readonly Locale[] = ['en', 'ja'];

type Catalog = Record<Locale, Record<string, string>>;

const messages: Catalog = { en, ja };

/** Picks the UI locale from a BCP 47 tag such as `navigator.language`. */
export function detectLocale(lang: string | undefined): Locale {
  return lang?.toLowerCase().startsWith('ja') ? 'ja' : 'en';
}

function interpolate(locale: Locale, template: string, params?: Params): string {
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (match, name: string) => {
    if (!(name in params)) return match;
    const value = params[name];
    // Numbers get locale-aware grouping (1,976,132); pre-formatted strings pass through.
    return typeof value === 'number' ? new Intl.NumberFormat(locale).format(value) : String(value);
  });
}

function lookup(catalog: Catalog, locale: Locale, key: string): string | undefined {
  return catalog[locale][key] ?? catalog.en[key];
}

/**
 * Translates `key` for `locale`. For a plural base key, `params.count` selects
 * `key.one` / `key.other` via `Intl.PluralRules`. Missing entries fall back to
 * English, and finally to the key itself.
 */
export function translate(
  locale: Locale,
  key: MessageKey | PluralKey,
  params?: Params,
  catalog: Catalog = messages,
): string {
  let template = lookup(catalog, locale, key);
  if (template === undefined && typeof params?.count === 'number') {
    const category = new Intl.PluralRules(locale).select(params.count);
    template =
      lookup(catalog, locale, `${key}.${category}`) ?? lookup(catalog, locale, `${key}.other`);
  }
  return interpolate(locale, template ?? key, params);
}

export function formatNumber(locale: Locale, value: number, options?: Intl.NumberFormatOptions) {
  return new Intl.NumberFormat(locale, options).format(value);
}

export function formatDate(
  locale: Locale,
  value: Date | number,
  options: Intl.DateTimeFormatOptions = { dateStyle: 'medium', timeStyle: 'short' },
) {
  return new Intl.DateTimeFormat(locale, options).format(value);
}

const BYTE_UNITS = ['B', 'KB', 'MB', 'GB', 'TB'] as const;

/**
 * Explorer-style size: 1024-based units labeled KB/MB/GB/TB, three significant
 * digits at most, locale-aware separators (e.g. "1.5 MB", "1,5 MB").
 */
export function formatBytes(locale: Locale, bytes: number): string {
  let value = Math.max(0, bytes);
  let unit = 0;
  while (value >= 1024 && unit < BYTE_UNITS.length - 1) {
    value /= 1024;
    unit++;
  }
  const digits = unit === 0 ? 0 : value >= 100 ? 0 : value >= 10 ? 1 : 2;
  const text = new Intl.NumberFormat(locale, {
    maximumFractionDigits: digits,
    minimumFractionDigits: 0,
  }).format(value);
  return `${text} ${BYTE_UNITS[unit]}`;
}
