<script lang="ts">
  import { itemMenu } from '../lib/itemMenu';
  import { results } from '../lib/stores/results.svelte';
  import { api, type ItemResult, type ResultFilter } from '../lib/api';
  import { hardlinkSkipMessage } from '../lib/duplicates';
  import { failureMessage } from '../lib/history';
  import { fmt, t, type MessageKey } from '../lib/i18n/index.svelte';
  import { codeMessage, PAGE_SIZE } from '../lib/preview';
  import ErrorBanner from './ErrorBanner.svelte';

  /**
   * Paged, filterable item results of a finished execution (Recycle Bin, online-only or
   * hardlink replacement).
   */
  let {
    previewId,
    kind = 'recycle',
  }: { previewId: number; kind?: 'recycle' | 'unpin' | 'hardlink' } = $props();

  const FILTERS: ResultFilter[] = ['all', 'skipped', 'failed', 'notRun'];

  let filter = $state<ResultFilter>('all');
  let rows = $state.raw<ItemResult[]>([]);
  let total = $state(0);
  let loading = $state(false);
  let error = $state<unknown>(null);
  let generation = 0;

  async function load(reset: boolean) {
    const gen = reset ? ++generation : generation;
    loading = true;
    try {
      const fetch =
        kind === 'unpin'
          ? api.unpinResultItems
          : kind === 'hardlink'
            ? api.hardlinkResultItems
            : api.actionResultItems;
      const page = await fetch(previewId, filter, reset ? 0 : rows.length, PAGE_SIZE);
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
    void filter;
    load(true);
  });

  function outcomeText(r: ItemResult): string {
    const o = r.outcome;
    switch (o.status) {
      case 'succeeded':
        if (r.action === 'hardlinkReplace') return t('duplicates.result.replacedItem');
        if (r.action === 'unpin')
          return o.unpin?.unexpectedFile
            ? t('online.result.unpinnedUnexpectedItem')
            : t('online.result.unpinnedItem');
        return o.deletedNotRecycled
          ? t('actions.result.deletedNotRecycledItem')
          : t('actions.result.succeededItem');
      case 'simulated':
        return t('actions.result.simulatedItem');
      case 'skipped': {
        const m =
          kind === 'hardlink'
            ? hardlinkSkipMessage(o.reason)
            : codeMessage('actions.skip', o.reason);
        return t(m.key, m.params);
      }
      case 'failed': {
        const m = failureMessage(o.code, o.message);
        return t(m.key, m.params);
      }
      case 'notRun':
        return t(`actions.result.notRunReason.${o.reason}` as MessageKey);
    }
  }
</script>

<div class="items">
  <div class="filters" role="group" aria-label={t('actions.filter.label')}>
    {#each FILTERS as f (f)}
      <button
        type="button"
        class:active={filter === f}
        aria-pressed={filter === f}
        onclick={() => (filter = f)}
      >
        {t(`actions.result.filter.${f}` as MessageKey)}
      </button>
    {/each}
  </div>
  {#if error}
    <ErrorBanner {error} ondismiss={() => (error = null)} />
  {/if}
  {#if rows.length === 0 && !loading}
    <p class="muted">{t('actions.noItems')}</p>
  {:else}
    <ul>
      {#each rows as r (r.node)}
        <li use:itemMenu={{ scanId: results.scanId, node: r.node }}>
          <span class="path" title={r.path}>{r.isDir ? '📁' : '📄'} {r.path}</span>
          <span class="muted">{outcomeText(r)}</span>
          <span class="num">{fmt.bytes(r.logical)}</span>
        </li>
      {/each}
    </ul>
    {#if rows.length < total}
      <button type="button" disabled={loading} onclick={() => load(false)}>
        {t('actions.showMore', { count: fmt.number(total - rows.length) })}
      </button>
    {/if}
  {/if}
</div>

<style>
  .items {
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
  }
  .filters {
    display: flex;
    gap: 0.4rem;
    flex-wrap: wrap;
  }
  .filters .active {
    background: var(--accent);
    color: var(--accent-fg);
  }
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  li {
    display: flex;
    gap: 0.75rem;
    align-items: baseline;
    padding: 0.2rem 0;
    border-bottom: 1px solid var(--border);
  }
  .path {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .num {
    font-variant-numeric: tabular-nums;
  }
  .muted {
    opacity: 0.75;
    font-size: 0.85rem;
  }
</style>
