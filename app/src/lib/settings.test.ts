import { describe, expect, it } from 'vitest';
import type { Settings } from './bindings/Settings';
import { GIB, MIB, fromForm, toForm, validate } from './settings';

const base: Settings = {
  schema_version: 1,
  language: 'system',
  review: { min_age_days: 365, min_size_bytes: GIB },
  bulk: { count: 1000, bytes: 10 * GIB },
  duplicate_min_size_bytes: MIB,
  dry_run: false,
  ai_templates: [{ name: 'X', url: 'https://x.test/?q={query}' }],
  ai_consent: false,
  ai_file_name_only: false,
  journal_retention_days: 90,
  online_only_follow_up_minutes: 5,
};

describe('settings form', () => {
  it('converts bytes to friendly units', () => {
    const f = toForm(base);
    expect(f.reviewSizeGiB).toBe(1);
    expect(f.bulkSizeGiB).toBe(10);
    expect(f.duplicateMinMiB).toBe(1);
  });

  it('round-trips and keeps fields the form does not edit', () => {
    expect(fromForm(toForm(base), base)).toEqual(base);
  });

  it('converts fractional units to whole bytes', () => {
    const f = { ...toForm(base), reviewSizeGiB: 0.5, duplicateMinMiB: 2.5 };
    const s = fromForm(f, base);
    expect(s.review.min_size_bytes).toBe(GIB / 2);
    expect(s.duplicate_min_size_bytes).toBe(2.5 * MIB);
  });

  it('accepts the defaults', () => {
    expect(validate(toForm(base))).toEqual({});
  });

  it('flags missing, fractional and out-of-range values', () => {
    const f = {
      ...toForm(base),
      reviewAgeDays: Number.NaN,
      bulkCount: 1.5,
      journalRetentionDays: 0,
      bulkSizeGiB: -1,
      followUpMinutes: 121,
    };
    expect(validate(f)).toEqual({
      reviewAgeDays: 'required',
      bulkCount: 'integer',
      journalRetentionDays: 'range',
      bulkSizeGiB: 'range',
      followUpMinutes: 'range',
    });
  });

  it('allows zero age and size for the review condition', () => {
    expect(validate({ ...toForm(base), reviewAgeDays: 0, reviewSizeGiB: 0 })).toEqual({});
  });
});
