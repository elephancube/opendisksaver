import { describe, expect, it } from 'vitest';
import { view } from './view.svelte';

describe('view store', () => {
  it('starts on scan and switches views', () => {
    expect(view.value).toBe('scan');
    view.show('results');
    expect(view.value).toBe('results');
    view.value = 'scan';
    expect(view.value).toBe('scan');
  });
});
