import { describe, expect, it } from 'vitest';
import { helperArgs } from './build-helper.mjs';

describe('helperArgs', () => {
  it('builds the debug helper by default and the release helper on request', () => {
    expect(helperArgs([])).toEqual(['build', '-p', 'ods-mft-helper']);
    expect(helperArgs(['--debug'])).toEqual(['build', '-p', 'ods-mft-helper']);
    expect(helperArgs(['--release'])).toEqual(['build', '-p', 'ods-mft-helper', '--release']);
  });
});
