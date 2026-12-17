import type { AiTemplate } from './bindings/AiTemplate';
import type { Settings } from './bindings/Settings';

export const MIB = 1024 ** 2;
export const GIB = 1024 ** 3;

/** Editable form values, in the units shown to the user. */
export interface SettingsForm {
  language: Settings['language'];
  reviewAgeDays: number;
  reviewSizeGiB: number;
  bulkCount: number;
  bulkSizeGiB: number;
  duplicateMinMiB: number;
  dryRun: boolean;
  journalRetentionDays: number;
  followUpMinutes: number;
  aiTemplates: AiTemplate[];
  aiFileNameOnly: boolean;
}

export type FormField = Exclude<
  keyof SettingsForm,
  'language' | 'dryRun' | 'aiTemplates' | 'aiFileNameOnly'
>;

/** Inclusive ranges mirroring `Settings::sanitize` (the backend clamps; the UI rejects). */
export const RANGES: Record<FormField, { min: number; max: number; integer: boolean }> = {
  reviewAgeDays: { min: 0, max: 36_500, integer: true },
  reviewSizeGiB: { min: 0, max: 1024, integer: false },
  bulkCount: { min: 1, max: 10_000_000, integer: true },
  bulkSizeGiB: { min: 1 / 1024, max: 102_400, integer: false },
  duplicateMinMiB: { min: 1 / MIB, max: 1024 * 1024, integer: false },
  journalRetentionDays: { min: 1, max: 3650, integer: true },
  followUpMinutes: { min: 1, max: 120, integer: true },
};

export type FieldError = 'required' | 'integer' | 'range';

export function toForm(s: Settings): SettingsForm {
  return {
    language: s.language,
    reviewAgeDays: s.review.min_age_days,
    reviewSizeGiB: roundUnit(s.review.min_size_bytes / GIB),
    bulkCount: s.bulk.count,
    bulkSizeGiB: roundUnit(s.bulk.bytes / GIB),
    duplicateMinMiB: roundUnit(s.duplicate_min_size_bytes / MIB),
    dryRun: s.dry_run,
    journalRetentionDays: s.journal_retention_days,
    followUpMinutes: s.online_only_follow_up_minutes,
    aiTemplates: s.ai_templates.map((t) => ({ ...t })),
    aiFileNameOnly: s.ai_file_name_only,
  };
}

/** Applies the form onto `base` (fields the form does not edit, such as AI templates, are kept). */
export function fromForm(form: SettingsForm, base: Settings): Settings {
  return {
    ...base,
    language: form.language,
    review: {
      min_age_days: form.reviewAgeDays,
      min_size_bytes: Math.round(form.reviewSizeGiB * GIB),
    },
    bulk: { count: form.bulkCount, bytes: Math.round(form.bulkSizeGiB * GIB) },
    duplicate_min_size_bytes: Math.round(form.duplicateMinMiB * MIB),
    dry_run: form.dryRun,
    journal_retention_days: form.journalRetentionDays,
    online_only_follow_up_minutes: form.followUpMinutes,
    ai_templates: form.aiTemplates.map((t) => ({ name: t.name.trim(), url: t.url.trim() })),
    ai_file_name_only: form.aiFileNameOnly,
  };
}

/** Returns an error per invalid numeric field; an empty object means the form can be saved. */
export function validate(form: SettingsForm): Partial<Record<FormField, FieldError>> {
  const errors: Partial<Record<FormField, FieldError>> = {};
  for (const field of Object.keys(RANGES) as FormField[]) {
    const value: unknown = form[field];
    const { min, max, integer } = RANGES[field];
    if (typeof value !== 'number' || Number.isNaN(value)) errors[field] = 'required';
    else if (integer && !Number.isInteger(value)) errors[field] = 'integer';
    else if (value < min || value > max) errors[field] = 'range';
  }
  return errors;
}

function roundUnit(value: number): number {
  return Math.round(value * 1000) / 1000;
}
