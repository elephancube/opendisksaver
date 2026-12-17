<script lang="ts">
  import ActionPreview from '../components/ActionPreview.svelte';
  import Breadcrumbs from '../components/Breadcrumbs.svelte';
  import FolderTree from '../components/FolderTree.svelte';
  import FallbackNotice from '../components/FallbackNotice.svelte';
  import SizeModeToggle from '../components/SizeModeToggle.svelte';
  import ScanSummary from '../components/ScanSummary.svelte';
  import Treemap from '../components/Treemap.svelte';
  import VerdictPanel from '../components/VerdictPanel.svelte';
  import OnlineOnlyPreview from '../components/OnlineOnlyPreview.svelte';
  import { api } from '../lib/api';
  import { onlineActionOffered } from '../lib/online';
  import { formatElapsed } from '../lib/scan';
  import { fmt, t } from '../lib/i18n/index.svelte';
  import { results } from '../lib/stores/results.svelte';
  import { selection } from '../lib/stores/selection.svelte';

  let open = $state(false);
  let verdictsOpen = $state(true);
  let actionOpen = $state(false);
  let onlineNodes = $state.raw<number[] | null>(null);
  let onlineOffered = $state(false);
  const picked = $derived(results.scanId === null ? 0 : selection.toSelection(results.scanId));
  /** Picked nodes (not rules) the online-only entry point would take. */
  const pickedNodes = $derived(picked === 0 ? [] : picked.nodes);
  const pickedCount = $derived(picked === 0 ? 0 : picked.nodes.length + picked.rules.length);

  // Offer "Make online-only…" for picked files and folders inside a sync folder the scan found
  // (any folder or file below it, not only the whole sync folder). The backend decides.
  $effect(() => {
    const scanId = results.scanId;
    const nodes = pickedNodes.slice(0, 50);
    onlineOffered = false;
    if (scanId === null || nodes.length === 0) return;
    let stale = false;
    Promise.all([
      api.getVerdictSummary(scanId),
      Promise.all(nodes.map((n) => api.getNode(scanId, n))),
    ]).then(
      ([s, details]) => {
        if (!stale)
          onlineOffered = onlineActionOffered(
            details.map((d) => d.path),
            s.syncRoots,
          );
      },
      () => {},
    );
    return () => {
      stale = true;
    };
  });
</script>

<section class="results">
  <h2 class="visually-hidden">{t('results.heading')}</h2>
  {#if results.scanId === null}
    <p class="empty">{t('results.empty')}</p>
  {:else}
    <div class="toolbar">
      <Breadcrumbs />
      <SizeModeToggle />
    </div>
    {#if results.summary}
      {@const s = results.summary}
      {#if s.fallbackReason}
        <FallbackNotice reason={s.fallbackReason} />
      {/if}
      {#if s.folderOnly}
        <p class="notice" role="status">{t('results.folderOnly')}</p>
      {/if}
      <div class="strip">
        <button
          type="button"
          class="strip-toggle"
          aria-expanded={open}
          aria-controls="scan-summary-details"
          onclick={() => (open = !open)}
        >
          <span aria-hidden="true">{open ? '▾' : '▸'}</span>
          <span class="strip-title">{t('results.summary.toggle')}</span>
          <span class="strip-line">
            {t('results.summary.line', {
              duration: formatElapsed(s.durationMs),
              files: fmt.number(s.totals.files),
              skipped: fmt.number(s.skipped),
            })}
          </span>
        </button>
        {#if open}
          <div id="scan-summary-details" class="strip-body"><ScanSummary summary={s} /></div>
        {/if}
      </div>
    {/if}
    <div class="strip">
      <button
        type="button"
        class="strip-toggle"
        aria-expanded={verdictsOpen}
        aria-controls="verdict-details"
        onclick={() => (verdictsOpen = !verdictsOpen)}
      >
        <span aria-hidden="true">{verdictsOpen ? '▾' : '▸'}</span>
        <span class="strip-title">{t('verdicts.heading')}</span>
      </button>
      {#if verdictsOpen}
        <div id="verdict-details" class="strip-body"><VerdictPanel /></div>
      {/if}
    </div>
    <div class="action-bar" role="toolbar" aria-label={t('actions.barLabel')}>
      <span>{t('actions.selected', { count: fmt.number(pickedCount) })}</span>
      <button type="button" disabled={pickedCount === 0} onclick={() => (actionOpen = true)}>
        {t('actions.open')}
      </button>
      {#if onlineOffered}
        <button type="button" onclick={() => (onlineNodes = pickedNodes)}>
          {t('actions.makeOnline')}
        </button>
      {/if}
      <button type="button" disabled={pickedCount === 0} onclick={() => selection.clear()}>
        {t('actions.clearSelection')}
      </button>
    </div>
    {#if actionOpen}
      <ActionPreview onclose={() => (actionOpen = false)} />
    {/if}
    {#if onlineNodes !== null}
      <OnlineOnlyPreview nodes={onlineNodes} onclose={() => (onlineNodes = null)} />
    {/if}
    <div class="panes">
      <div class="tree-pane"><FolderTree /></div>
      <div class="map-pane" aria-label={t('results.treemapLabel')}>
        <Treemap />
      </div>
    </div>
  {/if}
</section>

<style>
  .results {
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
    height: calc(100vh - 7rem);
    min-height: 20rem;
  }
  .notice {
    margin: 0;
    padding: 0.5rem 0.75rem;
    background: var(--surface);
    border: 1px solid var(--border);
    border-left: 4px solid var(--accent);
    border-radius: var(--radius);
  }
  .toolbar {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 1rem;
  }
  .strip-toggle {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    width: 100%;
    padding: 0.2rem 0.5rem;
    text-align: left;
    font: inherit;
    color: inherit;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    cursor: pointer;
  }
  .strip-title {
    font-weight: 600;
  }
  .strip-line {
    opacity: 0.8;
    font-variant-numeric: tabular-nums;
  }
  .strip-body {
    max-height: 40vh;
    overflow: auto;
    margin-top: 0.25rem;
  }
  .action-bar {
    display: flex;
    align-items: center;
    gap: 0.5rem;
  }
  .panes {
    display: grid;
    grid-template-columns: minmax(20rem, 2fr) 3fr;
    gap: 0.75rem;
    flex: 1;
    min-height: 0;
  }
  .tree-pane,
  .map-pane {
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
  }
  .empty {
    opacity: 0.8;
  }
</style>
