import {
  detectLocale,
  formatBytes,
  formatDate,
  formatNumber,
  translate,
  type Locale,
  type MessageKey,
  type Params,
  type PluralKey,
} from './core';

export { LOCALES, type Locale, type MessageKey, type PluralKey } from './core';

let current = $state<Locale>(
  detectLocale(typeof navigator === 'undefined' ? undefined : navigator.language),
);

/** Reactive locale; assigning to `.value` re-renders every `t()` call site. */
export const locale = {
  get value(): Locale {
    return current;
  },
  set value(next: Locale) {
    current = next;
  },
};

export function t(key: MessageKey | PluralKey, params?: Params): string {
  return translate(current, key, params);
}

export const fmt = {
  number: (value: number, options?: Intl.NumberFormatOptions) =>
    formatNumber(current, value, options),
  date: (value: Date | number, options?: Intl.DateTimeFormatOptions) =>
    formatDate(current, value, options),
  bytes: (bytes: number) => formatBytes(current, bytes),
};
