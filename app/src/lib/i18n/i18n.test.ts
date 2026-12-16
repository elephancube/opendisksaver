import { describe, expect, it } from 'vitest';
import { detectLocale, formatBytes, translate } from './core';

describe('translate', () => {
  it('interpolates params', () => {
    expect(translate('en', 'demo.freeSpace', { size: '1 GB' })).toBe('1 GB free');
    expect(translate('ja', 'demo.freeSpace', { size: '1 GB' })).toBe('空き 1 GB');
  });
  it('keeps unknown placeholders intact', () => {
    expect(translate('en', 'demo.freeSpace')).toBe('{size} free');
  });
  it('selects plural forms', () => {
    expect(translate('en', 'demo.itemCount', { count: 1 })).toBe('1 item');
    expect(translate('en', 'demo.itemCount', { count: 2 })).toBe('2 items');
    expect(translate('ja', 'demo.itemCount', { count: 1 })).toBe('1 件');
  });
  it('falls back to en, then to the key', () => {
    const catalog = { en: { 'demo.freeSpace': '{size} free' }, ja: {} };
    expect(translate('ja', 'demo.freeSpace', { size: 'X' }, catalog)).toBe('X free');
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
