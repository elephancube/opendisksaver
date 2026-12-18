<script lang="ts">
  import { itemMenu } from '../lib/itemMenu';
  import { results } from '../lib/stores/results.svelte';
  import { api, type Excluded } from '../lib/api';
  import { fmt, t } from '../lib/i18n/index.svelte';
  import { excludedMessages, PAGE_SIZE } from '../lib/preview';
  import ErrorBanner from './ErrorBanner.svelte';

  /**
   * Paged list of the selections a preview does not act on, with the translated reasons.
   * `kind` selects the preview type (Recycle Bin or "make online-only").
   */
  let { previewId, kind = 'recycle' }: { previewId: number; kind?: 'recycle' | 'unpin' } = $props();

  let rows = $state.raw<Excluded[]>([]);
  let total = $state(0);
  let loading = $state(false);
  let error = $state<unknown>(null);
  let generation = 0;

  async function load(reset: boolean) {
    const gen = reset ? ++generation : generation;
    loading = true;
    try {
      const fetch = kind === 'unpin' ? api.unpinPreviewExcluded : api.actionPreviewExcluded;
      const page = await fetch(previewId, reset ? 0 : rows.length, PAGE_SIZE);
      if (gen !== generation) return;
      rows = reset ? page.items : [...rows, ...page.items];
      total = page.total;
    } catch (e) {
      if (gen === generation) error = e;
    } finally {
      if (gen === generation) loading = false;
    }
  }

  $effect(() => {
    void previewId;
    load(true);
  });
</script>

{#if error}
  <ErrorBanner {error} ondismiss={() => (error = null)} />
{/if}
<ul class="excluded">
  {#each rows as x (x.node)}
    <li use:itemMenu={{ scanId: results.scanId, node: x.node }}>
      <span class="path" title={x.path}>{x.path || `#${x.node}`}</span>
      <span class="why">
        {#each excludedMessages(x) as m, i (i)}
          {#if i > 0}<span aria-hidden="true"> · </span>{/if}{t(m.key, m.params)}
        {/each}
      </span>
    </li>
  {/each}
</ul>
{#if rows.length < total}
  <button type="button" disabled={loading} onclick={() => load(false)}>
    {t('actions.showMore', { count: fmt.number(total - rows.length) })}
  </button>
{/if}

<style>
  .excluded {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  li {
    display: flex;
    flex-direction: column;
    padding: 0.2rem 0;
    border-bottom: 1px solid var(--border);
  }
  .path {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .why {
    font-size: 0.85rem;
    opacity: 0.8;
  }
</style>
