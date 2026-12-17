import { api, type Settings, type SettingsView } from '../api';
import { detectLocale } from '../i18n/core';
import { locale } from '../i18n/index.svelte';

let current = $state<SettingsView | null>(null);

/** Applies the persisted language; `system` follows the OS language. */
export function applyLanguage(language: Settings['language']): void {
  locale.value =
    language === 'system'
      ? detectLocale(typeof navigator === 'undefined' ? undefined : navigator.language)
      : language;
}

/** Persisted settings (loaded once at startup, replaced on every save). */
export const settings = {
  get view(): SettingsView | null {
    return current;
  },
  get value(): Settings | null {
    return current?.settings ?? null;
  },
  async load(): Promise<void> {
    current = await api.getSettings();
    applyLanguage(current.settings.language);
  },
  /** Saves `next`; rejects with the backend error if it could not be written. */
  async save(next: Settings): Promise<SettingsView> {
    const saved = await api.updateSettings(next);
    current = saved;
    applyLanguage(saved.settings.language);
    return saved;
  },
  /** Changes only the language (header switch). The UI switches at once. */
  async setLanguage(language: Settings['language']): Promise<void> {
    applyLanguage(language);
    if (current) await settings.save({ ...current.settings, language });
  },
};
