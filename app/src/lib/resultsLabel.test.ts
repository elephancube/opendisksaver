import { describe, expect, it } from 'vitest';
import { formatStamp, truncateTarget } from './resultsLabel';

describe('results label', () => {
  const ms = new Date(2026, 11, 18, 9, 1).getTime();

  it('formats a short local stamp for both languages', () => {
    expect(formatStamp('ja', ms)).toBe('12/18 9:01');
    expect(formatStamp('en', ms)).toBe('12/18 9:01');
  });

  it('uses 24-hour time', () => {
    expect(formatStamp('en', new Date(2026, 0, 2, 0, 5).getTime())).toBe('1/2 0:05');
    expect(formatStamp('en', new Date(2026, 0, 2, 15, 30).getTime())).toBe('1/2 15:30');
  });

  it('truncates long targets with an ellipsis', () => {
    expect(truncateTarget('C:\\')).toBe('C:\\');
    const long = 'D:\\' + 'x'.repeat(40);
    const out = truncateTarget(long, 10);
    expect([...out]).toHaveLength(10);
    expect(out.endsWith('…')).toBe(true);
  });
});
