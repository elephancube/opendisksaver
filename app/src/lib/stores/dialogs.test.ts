import { describe, expect, it } from 'vitest';
import { dialogs } from './dialogs.svelte';
import { view } from './view.svelte';

describe('dialogs store', () => {
  it('opens and closes without touching the view', () => {
    view.show('results');
    dialogs.show('settings');
    expect(dialogs.open).toBe('settings');
    expect(view.value).toBe('results');
    dialogs.close();
    expect(dialogs.open).toBeNull();
  });
});
