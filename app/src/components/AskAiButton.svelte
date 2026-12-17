<script lang="ts">
  import type { AskItem } from '../lib/askai/question';
  import { t } from '../lib/i18n/index.svelte';
  import { askAi } from '../lib/stores/askai.svelte';

  /** Opens the "Ask AI" dialog for one item. */
  let { item }: { item: AskItem } = $props();
</script>

<button type="button" class="ask" title={t('askai.button.title')} onclick={() => askAi.open(item)}>
  {t('askai.button')}
</button>

<style>
  .ask {
    font: inherit;
    font-size: 0.8em;
    color: inherit;
    background: transparent;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 0 0.4rem;
    cursor: pointer;
    white-space: nowrap;
  }
</style>
