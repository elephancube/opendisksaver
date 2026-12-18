<script lang="ts">
  import ActionPreview from '../components/ActionPreview.svelte';
  import NavButtons from '../components/NavButtons.svelte';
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
  import { layout } from '../lib/stores/layout.svelte';
  import { KEY_STEP, clampRatio, ratioFromPointer } from '../lib/splitter';
  import { allowsNativeMenu } from '../lib/contextMenu';
  import { selection } from '../lib/stores/selection.svelte';

  let panes: HTMLDivElement | undefined = $state();
  let panesWidth = $state(0);
  let dragging = $state(false);
  const SPLITTER_PX = 12;
  /** Ratio actually applied: the stored one limited so both panes stay usable. */
  const ratio = $derived(clampRatio(layout.splitRatio, Math.max(panesWidth - SPLITTER_PX, 0)));

  function onSplitterDown(e: PointerEvent) {
    dragging = true;
    (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    e.preventDefault();
  }
  function onSplitterMove(e: PointerEvent) {
    if (!dragging || !panes) return;
    const rect = panes.getBoundingClientRect();
    const total = rect.width - SPLITTER_PX;
    layout.splitRatio = ratioFromPointer(e.clientX - rect.left - SPLITTER_PX / 2, total);
  }
  function onSplitterUp(e: PointerEvent) {
    dragging = false;
    (e.currentTarget as HTMLElement).releasePointerCapture(e.pointerId);
  }
  function onSplitterKey(e: KeyboardEvent) {
    const total = Math.max(panesWidth - SPLITTER_PX, 0);
    let next: number | null = null;
    if (e.key === 'ArrowLeft') next = ratio - KEY_STEP;
    else if (e.key === 'ArrowRight') next = ratio + KEY_STEP;
    else if (e.key === 'Home') next = 0;
    else if (e.key === 'End') next = 1;
    if (next === null) return;
    e.preventDefault();
    layout.splitRatio = clampRatio(next, total);
  }

  /** Back/Up shortcuts; ignored while typing or inside a dialog. */
  function onKeydown(e: KeyboardEvent) {
    if (e.defaultPrevented || !(e.target instanceof Element)) return;
    if (allowsNativeMenu(e.target) || e.target.closest('dialog, select')) return;
    if (e.altKey && !e.ctrlKey && !e.metaKey) {
      if (e.key === 'ArrowLeft') results.back();
      else if (e.key === 'ArrowRight') results.forward();
      else if (e.key === 'ArrowUp') results.up();
      else return;
    } else if (e.key === 'Backspace' && !e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey) {
      results.up();
    } else return;
    e.preventDefault();
  }
  /** Mouse back (button 3) and forward (button 4) buttons. */
  function onMouseUp(e: MouseEvent) {
    if (e.button !== 3 && e.button !== 4) return;
    if (e.target instanceof Element && e.target.closest('dialog')) return;
    e.preventDefault();
    if (e.button === 3) results.back();
    else results.forward();
  }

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

<svelte:window onkeydown={onKeydown} onmouseup={onMouseUp} />

<section class="results">
  <h2 class="visually-hidden">{t('results.heading')}</h2>
  {#if results.scanId === null}
    <p class="empty">{t('results.empty')}</p>
  {:else}
    <div class="toolbar">
      <div class="nav-row">
        <NavButtons />
        <Breadcrumbs />
      </div>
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
    <div
      class="panes"
      bind:this={panes}
      bind:clientWidth={panesWidth}
      style:grid-template-columns="minmax(0, {ratio}fr) {SPLITTER_PX}px minmax(0, {1 - ratio}fr)"
    >
      <div class="tree-pane"><FolderTree /></div>
      <!-- A focusable separator is an interactive widget (WAI-ARIA window splitter). -->
      <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
      <div
        class="splitter"
        class:dragging
        role="separator"
        aria-orientation="vertical"
        aria-label={t('results.split.label')}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={Math.round(ratio * 100)}
        tabindex="0"
        onpointerdown={onSplitterDown}
        onpointermove={onSplitterMove}
        onpointerup={onSplitterUp}
        onpointercancel={onSplitterUp}
        onkeydown={onSplitterKey}
      ></div>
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
  .nav-row {
    display: flex;
    align-items: center;
    gap: 0.75rem;
    min-width: 0;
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
    gap: 0;
    flex: 1;
    min-height: 0;
  }
  .splitter {
    cursor: col-resize;
    touch-action: none;
    background: linear-gradient(var(--border), var(--border)) center / 2px 100% no-repeat;
  }
  .splitter:hover,
  .splitter.dragging,
  .splitter:focus-visible {
    background-color: color-mix(in srgb, var(--accent) 25%, transparent);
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
