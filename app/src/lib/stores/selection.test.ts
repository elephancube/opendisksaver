import { describe, expect, it } from 'vitest';
import { selection } from './selection.svelte';

describe('selection', () => {
  it('collects picks per scan and drops them for another scan', () => {
    selection.clear();
    selection.toggleNode(5, 1);
    selection.toggleNode(3, 1);
    selection.toggleRule('t.tmp', 1);
    expect(selection.count).toBe(3);
    expect(selection.toSelection(1)).toEqual({ nodes: [3, 5], rules: ['t.tmp'] });
    expect(selection.toSelection(2)).toEqual({ nodes: [], rules: [] });
    selection.toggleNode(5, 1);
    expect(selection.hasNode(5, 1)).toBe(false);
    selection.toggleNode(9, 2);
    expect(selection.toSelection(2)).toEqual({ nodes: [9], rules: [] });
    expect(selection.hasNode(3, 1)).toBe(false);
  });

  it('acted clears the picks and bumps the version', () => {
    selection.toggleNode(1, 3);
    const v = selection.version;
    selection.acted();
    expect(selection.count).toBe(0);
    expect(selection.version).toBe(v + 1);
  });
});
