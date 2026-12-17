<script lang="ts">
  import { onMount } from 'svelte';
  import { api, type OperationSummary } from '../lib/api';
  import ErrorBanner from '../components/ErrorBanner.svelte';
  import HistoryOperation from '../components/HistoryOperation.svelte';
  import { OPERATION_PAGE } from '../lib/history';
  import { t } from '../lib/i18n/index.svelte';
  import { settings } from '../lib/stores/settings.svelte';
  import { startupNotice } from '../lib/stores/startup.svelte';

  let ops = $state<OperationSummary[]>([]);
  let total = $state(0);
  let loaded = $state(false);
  let error = $state<unknown>(null);
  let exported = $state<string | null>(null);

  const retentionDays = $derived(settings.value?.journal_retention_days ?? 90);

  /** Reloads everything shown so far (after an undo the counts and order change). */
  async function load(more = false) {
    error = null;
    try {
      const offset = more ? ops.length : 0;
      const limit = more ? OPERATION_PAGE : Math.max(OPERATION_PAGE, ops.length);
      const page = await api.historyList(offset, limit);
      ops = more ? [...ops, ...page.items] : page.items;
      total = page.total;
    } catch (e) {
      error = e;
    } finally {
      loaded = true;
    }
  }

  onMount(() => {
    void load();
    // Opening the history counts as having seen the startup notice.
    startupNotice.acknowledge().catch(() => {});
  });

  async function exportAll() {
    error = null;
    exported = null;
    try {
      exported = await api.historyExportCsv(null);
    } catch (e) {
      error = e;
    }
  }
</script>

<section class="history">
  <div class="top">
    <h2>{t('history.heading')}</h2>
    <button type="button" disabled={total === 0} onclick={() => void exportAll()}>
      {t('history.exportAll')}
    </button>
  </div>

  <div class="note" role="note">
    <p>{t('history.note.undo')}</p>
    <p>{t('history.note.permanent')}</p>
    <p>{t('history.note.retention', { days: retentionDays })}</p>
  </div>

  {#if error}
    <ErrorBanner {error} ondismiss={() => (error = null)} />
  {/if}
  {#if exported}
    <p class="status" role="status">{t('history.exported', { path: exported })}</p>
  {/if}

  {#if !loaded}
    <p>{t('tree.loading')}</p>
  {:else if ops.length === 0 && !error}
    <p>{t('history.empty')}</p>
  {:else}
    <ul class="ops">
      {#each ops as op (op.id)}
        <HistoryOperation {op} onchanged={() => void load()} />
      {/each}
    </ul>
    {#if ops.length < total}
      <button type="button" onclick={() => void load(true)}>
        {t('history.showMore', { count: total - ops.length })}
      </button>
    {/if}
  {/if}
</section>

<style>
  .history {
    max-width: 64rem;
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
  }
  .top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 1rem;
  }
  h2 {
    margin: 0;
  }
  .note {
    padding: 0.5rem 0.75rem;
    border: 1px solid var(--border);
    border-left: 4px solid var(--accent);
    border-radius: var(--radius);
    background: var(--surface);
    font-size: 0.9rem;
  }
  .note p {
    margin: 0.15rem 0;
  }
  .status {
    margin: 0;
    word-break: break-all;
  }
  .ops {
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
  }
  button {
    font: inherit;
    color: inherit;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 0.3rem 0.9rem;
    cursor: pointer;
    align-self: flex-start;
  }
  button:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }
</style>
