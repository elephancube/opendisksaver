import { describe, expect, it } from 'vitest';
import { checkI18n } from './check-i18n.mjs';

describe('checkI18n', () => {
  it('accepts matching locales', () => {
    expect(checkI18n({ a: 'Hi {name}', b: 'x' }, { a: '{name} さん', b: 'y' })).toEqual([]);
  });
  it('reports missing keys in both directions', () => {
    const errors = checkI18n({ a: 'x', b: 'y' }, { a: 'x', c: 'z' });
    expect(errors.some((e) => e.includes('ja: missing key "b"'))).toBe(true);
    expect(errors.some((e) => e.includes('en: missing key "c"'))).toBe(true);
  });
  it('reports placeholder mismatch', () => {
    const errors = checkI18n({ a: '{n} files' }, { a: '{count} 件' });
    expect(errors).toHaveLength(1);
    expect(errors[0]).toContain('placeholder mismatch');
  });
  it('reports empty strings', () => {
    const errors = checkI18n({ a: 'x' }, { a: '  ' });
    expect(errors[0]).toContain('empty');
  });
});
