import en from './i18n/locales/en.json';
import type { MessageKey, Params } from './i18n/core';

/** Error shape returned by backend commands (swappable for a ts-rs type later). */
export interface BackendError {
  code: string;
  params?: Params;
}

export interface ErrorMessage {
  key: MessageKey;
  params?: Params;
}

export function isBackendError(value: unknown): value is BackendError {
  return (
    typeof value === 'object' &&
    value !== null &&
    typeof (value as { code?: unknown }).code === 'string'
  );
}

/** Maps a backend error to an i18n key `error.<code>`, falling back to `error.unknown`. */
export function errorMessage(error: unknown): ErrorMessage {
  if (isBackendError(error)) {
    const key = `error.${error.code}`;
    if (key in en) return { key: key as MessageKey, params: error.params };
  }
  return { key: 'error.unknown' };
}
