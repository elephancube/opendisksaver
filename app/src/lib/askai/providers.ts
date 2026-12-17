/*
 * Ported from askai-button (packages/core/src/providers.ts), MIT License,
 * Copyright (c) 2026 Elephancube Inc. See THIRD_PARTY_NOTICES.md at the repository root.
 * Adapted for OpenDiskSaver: the registry is reduced to the default definitions, templates
 * are stored in the app settings, and only the https: scheme is accepted.
 */

import type { AiTemplate } from '../bindings/AiTemplate';

/** The placeholder that is replaced by the percent-encoded question. */
export const QUERY_PLACEHOLDER = '{query}';

export const MAX_TEMPLATES = 20;
export const MAX_NAME_CHARS = 64;
export const MAX_URL_CHARS = 2048;

interface ProviderDef {
  id: string;
  name: string | { en: string; ja: string };
  urlTemplate: string;
}

// The `q` parameter is not documented by any of these services and may change.
// These are defaults only: users can edit, add and remove templates in the settings.
const DEFAULT_PROVIDERS: ProviderDef[] = [
  { id: 'chatgpt', name: 'ChatGPT', urlTemplate: 'https://chatgpt.com/?q={query}' },
  { id: 'claude', name: 'Claude', urlTemplate: 'https://claude.ai/new?q={query}' },
  {
    id: 'googleai',
    name: { en: 'Google AI Mode', ja: 'Google AIモード' },
    urlTemplate: 'https://www.google.com/search?udm=50&q={query}',
  },
];

/** The default templates with names in `lang`. */
export function defaultTemplates(lang: 'en' | 'ja'): AiTemplate[] {
  return DEFAULT_PROVIDERS.map((def) => ({
    name: typeof def.name === 'string' ? def.name : def.name[lang],
    url: def.urlTemplate,
  }));
}

export type TemplateError = 'name' | 'tooLong' | 'scheme' | 'host' | 'placeholder';

/**
 * Checks one template. Only `https:` is allowed, the host must be fixed (the placeholder may
 * only appear after it) and the placeholder must be present. Returns null when valid.
 */
export function validateTemplate(tpl: AiTemplate): TemplateError | null {
  const name = tpl.name.trim();
  const url = tpl.url.trim();
  if (name === '' || Array.from(name).length > MAX_NAME_CHARS) return 'name';
  if (Array.from(url).length > MAX_URL_CHARS) return 'tooLong';
  if (!/^https:\/\//i.test(url)) return 'scheme';
  const authority = /^https:\/\/([^/?#]*)/i.exec(url)?.[1] ?? '';
  if (authority === '' || authority.includes('{') || authority.includes('@')) return 'host';
  if (!url.includes(QUERY_PLACEHOLDER)) return 'placeholder';
  try {
    const probe = new URL(url.split(QUERY_PLACEHOLDER).join('x'));
    if (probe.protocol !== 'https:') return 'scheme';
  } catch {
    return 'host';
  }
  return null;
}

/** First error of the list, per row (null = valid). Also limits the number of templates. */
export function validateTemplates(templates: AiTemplate[]): Array<TemplateError | null> {
  return templates.map((t, i) => (i >= MAX_TEMPLATES ? 'tooLong' : validateTemplate(t)));
}
