import { describe, expect, it } from 'vitest';
import { detectLocale, formatBytes, translate } from './core';

describe('translate', () => {
  it('interpolates params', () => {
    expect(translate('en', 'error.pathNotFound', { path: 'C:\\x' })).toBe('Path not found: C:\\x');
    expect(translate('ja', 'scan.volume.free', { free: '1 GB', total: '2 GB' })).toBe(
      '2 GB 中 1 GB 空き',
    );
  });
  it('keeps unknown placeholders intact', () => {
    expect(translate('en', 'error.accessDenied')).toBe('Access denied: {path}');
  });
  it('selects plural forms', () => {
    expect(translate('en', 'scan.volumeCount', { count: 1 })).toBe('1 drive found');
    expect(translate('en', 'scan.volumeCount', { count: 2 })).toBe('2 drives found');
    expect(translate('ja', 'scan.volumeCount', { count: 1 })).toBe('1個のドライブが見つかりました');
  });
  it('groups digits of numeric params', () => {
    expect(translate('en', 'scan.volumeCount', { count: 1976132 })).toBe('1,976,132 drives found');
    expect(translate('ja', 'scan.volumeCount', { count: 1976132 })).toBe(
      '1,976,132個のドライブが見つかりました',
    );
  });
  it('falls back to en, then to the key', () => {
    const catalog = { en: { 'error.pathNotFound': 'nf {path}' }, ja: {} };
    expect(translate('ja', 'error.pathNotFound', { path: 'X' }, catalog)).toBe('nf X');
    expect(translate('en', 'no.such.key' as never)).toBe('no.such.key');
  });
});

describe('detectLocale', () => {
  it('maps ja* to ja and everything else to en', () => {
    expect(detectLocale('ja-JP')).toBe('ja');
    expect(detectLocale('en-US')).toBe('en');
    expect(detectLocale(undefined)).toBe('en');
  });
});

describe('formatBytes', () => {
  it('uses 1024-based KB/MB/GB/TB', () => {
    expect(formatBytes('en', 0)).toBe('0 B');
    expect(formatBytes('en', 1023)).toBe('1,023 B');
    expect(formatBytes('en', 1024)).toBe('1 KB');
    expect(formatBytes('en', 1.5 * 1024 ** 2)).toBe('1.5 MB');
    expect(formatBytes('en', 25 * 1024 ** 3)).toBe('25 GB');
    expect(formatBytes('en', 2 * 1024 ** 4)).toBe('2 TB');
  });
  it('formats numbers per locale', () => {
    expect(formatBytes('en', 1536 * 1024 ** 3)).toBe('1.5 TB');
    expect(formatBytes('ja', 123.456 * 1024)).toBe('123 KB');
  });
});
