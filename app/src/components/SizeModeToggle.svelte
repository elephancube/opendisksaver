<script lang="ts">
  import { t } from '../lib/i18n/index.svelte';
  import { results } from '../lib/stores/results.svelte';
  import type { SizeMode } from '../lib/api';

  const modes: { mode: SizeMode; key: 'results.sizeKind.logical' | 'results.sizeKind.physical' }[] =
    [
      { mode: 'logical', key: 'results.sizeKind.logical' },
      { mode: 'allocated', key: 'results.sizeKind.physical' },
    ];
</script>

<div class="toggle" role="group" aria-label={t('results.sizeMode.label')}>
  {#each modes as { mode, key } (mode)}
    <button
      type="button"
      aria-pressed={results.sizeMode === mode}
      onclick={() => (results.sizeMode = mode)}
    >
      {t(key)}
    </button>
  {/each}
</div>

<style>
  .toggle {
    display: inline-flex;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    overflow: hidden;
  }
  button {
    font: inherit;
    padding: 0.25rem 0.7rem;
    border: 0;
    background: var(--surface);
    color: var(--fg);
    cursor: pointer;
  }
  button + button {
    border-left: 1px solid var(--border);
  }
  button[aria-pressed='true'] {
    background: var(--accent);
    color: var(--accent-fg);
  }
</style>
