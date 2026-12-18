<script lang="ts">
  import { itemMenu } from '../lib/itemMenu';
  import { results } from '../lib/stores/results.svelte';
  import { api, type PreviewFilter, type PreviewRow } from '../lib/api';
  import { fmt, t, type MessageKey } from '../lib/i18n/index.svelte';
  import { notRecyclableMessage, PAGE_SIZE } from '../lib/preview';
  import AskAiButton from './AskAiButton.svelte';
  import ErrorBanner from './ErrorBanner.svelte';

  /** Paged, filterable list of the accepted items of a preview. */
  let { previewId, hasNotRecyclable }: { previewId: number; hasNotRecyclable: boolean } = $props();

  const FILTERS: PreviewFilter[] = ['all', 'recyclable', 'notRecyclable'];

  let filter = $state<PreviewFilter>('all');
  let rows = $state.raw<PreviewRow[]>([]);
  let total = $state(0);
  let loading = $state(false);
  let error = $state<unknown>(null);
  /** Bumped on filter / preview change so late pages of an older query are dropped. */
  let generation = 0;

  async function load(reset: boolean) {
    const gen = reset ? ++generation : generation;
    const offset = reset ? 0 : rows.length;
    loading = true;
    try {
      const page = await api.actionPreviewItems(previewId, filter, offset, PAGE_SIZE);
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
</script>

<div class="items">
  <div class="filters" role="group" aria-label={t('actions.filter.label')}>
    {#each FILTERS as f (f)}
      {#if f === 'all' || hasNotRecyclable}
        <button
          type="button"
          class:active={filter === f}
          aria-pressed={filter === f}
          onclick={() => (filter = f)}
        >
          {t(`actions.filter.${f}` as MessageKey)}
        </button>
      {/if}
    {/each}
  </div>
  {#if error}
    <ErrorBanner {error} ondismiss={() => (error = null)} />
  {/if}
  {#if rows.length === 0 && !loading}
    <p class="muted">{t('actions.noItems')}</p>
  {:else}
    <table>
      <thead>
        <tr>
          <th scope="col">{t('actions.col.path')}</th>
          <th scope="col">{t('actions.col.note')}</th>
          <th scope="col" class="num">{t('actions.col.size')}</th>
        </tr>
      </thead>
      <tbody>
        {#each rows as r (r.node)}
          <tr use:itemMenu={{ scanId: results.scanId, node: r.node }}>
            <td class="path" title={r.path}>{r.isDir ? '📁' : '📄'} {r.path}</td>
            <td class="notes">
              {#if r.recyclability.kind === 'notRecyclable'}
                <span class="tag danger">
                  {t(notRecyclableMessage(r.recyclability.reason).key)}
                </span>
              {/if}
              {#if r.hardlinked}
                <span class="tag">{t('actions.hardlinkTag')}</span>
              {/if}
              {#if r.verdict === 'review' || r.verdict === 'unclassified'}
                <span class="tag warn">
                  {t('actions.verdictTag', { verdict: t(`verdict.${r.verdict}` as MessageKey) })}
                </span>
              {/if}
              <AskAiButton
                item={{ path: r.path, isDir: r.isDir, sizeBytes: r.logical, verdict: r.verdict }}
              />
            </td>
            <td class="num">{fmt.bytes(r.logical)}</td>
          </tr>
        {/each}
      </tbody>
    </table>
    {#if rows.length < total}
      <button type="button" class="more" disabled={loading} onclick={() => load(false)}>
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
  }
  .filters .active {
    background: var(--accent);
    color: var(--accent-fg);
  }
  table {
    width: 100%;
    border-collapse: collapse;
    table-layout: fixed;
  }
  th,
  td {
    text-align: left;
    padding: 0.2rem 0.4rem;
    border-bottom: 1px solid var(--border);
  }
  th:nth-child(2),
  td:nth-child(2) {
    width: 40%;
  }
  th.num,
  td.num {
    width: 7rem;
    text-align: right;
    font-variant-numeric: tabular-nums;
  }
  .path {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .tag {
    display: inline-block;
    margin: 0 0.25rem 0.1rem 0;
    padding: 0 0.3rem;
    font-size: 0.8em;
    border: 1px solid var(--border);
    border-radius: var(--radius);
  }
  .tag.danger {
    color: var(--danger-fg);
    border-color: var(--danger-fg);
  }
  .tag.warn {
    border-color: #d97706;
  }
  .muted {
    opacity: 0.75;
  }
  .more {
    align-self: flex-start;
  }
</style>
