import { describe, expect, it } from 'vitest';
import { errorMessage, isBackendError } from './errors';

describe('errorMessage', () => {
  it('maps a known code to error.<code> and keeps params', () => {
    expect(errorMessage({ code: 'accessDenied', params: { path: 'C:\\x' } })).toEqual({
      key: 'error.accessDenied',
      params: { path: 'C:\\x' },
    });
  });
  it('maps scan and query error codes', () => {
    expect(errorMessage({ code: 'scan.stale', params: {} }).key).toBe('error.scan.stale');
    expect(errorMessage({ code: 'invalidNode', params: { node: 3 } }).key).toBe(
      'error.invalidNode',
    );
  });
  it('falls back to error.unknown for unknown codes and non-errors', () => {
    expect(errorMessage({ code: 'nope' })).toEqual({ key: 'error.unknown' });
    expect(errorMessage(new Error('x'))).toEqual({ key: 'error.unknown' });
    expect(errorMessage('boom')).toEqual({ key: 'error.unknown' });
    expect(errorMessage(null)).toEqual({ key: 'error.unknown' });
  });
  it('recognizes backend errors', () => {
    expect(isBackendError({ code: 'a' })).toBe(true);
    expect(isBackendError({ code: 1 })).toBe(false);
  });
});
