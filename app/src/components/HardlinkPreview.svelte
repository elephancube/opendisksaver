<script lang="ts">
  import { itemMenu } from '../lib/itemMenu';
  import { untrack } from 'svelte';
  import {
    api,
    type ActionEvent,
    type ExecProgress,
    type ExecutionSummary,
    type GroupPick,
    type HardlinkExcluded,
    type HardlinkPreviewHandle,
    type HardlinkRow,
  } from '../lib/api';
  import {
    REQUIRED_HARDLINK_WARNINGS,
    canExecuteHardlink,
    extraHardlinkWarnings,
    hardlinkConfirmation,
    hardlinkExcludedMessages,
    hardlinkWarningMessage,
  } from '../lib/duplicates';
  import { fmt, t, type MessageKey } from '../lib/i18n/index.svelte';
  import { codeMessage, PAGE_SIZE, resultRows } from '../lib/preview';
  import { results } from '../lib/stores/results.svelte';
  import { view } from '../lib/stores/view.svelte';
  import ErrorBanner from './ErrorBanner.svelte';
  import ResultItems from './ResultItems.svelte';

  /**
   * Preview -> confirm -> execute -> result dialog of "replace duplicates with hardlinks"
   * (spec 8.3, 12). The four warnings of 8.3 are always shown and have to be acknowledged. The
   * backend validates the picks, re-validates every pair before it runs and compares the two
   * files byte by byte right before relinking; this dialog never decides what is allowed.
   */
  let {
    picks,
    onclose,
    onfinished,
  }: {
    picks: GroupPick[];
    onclose: () => void;
    /** Called when an execution finished (real or dry run). */
    onfinished?: (outcome: ExecutionSummary) => void;
  } = $props();

  type Phase = 'loading' | 'preview' | 'running' | 'done';
  let phase = $state<Phase>('loading');
  let handle = $state.raw<HardlinkPreviewHandle | null>(null);
  let error = $state<unknown>(null);
  let typed = $state('');
  let understood = $state(false);
  let progress = $state.raw<ExecProgress | null>(null);
  let outcome = $state.raw<ExecutionSummary | null>(null);
  let cancelling = $state(false);
  let showPairs = $state(false);
  let showExcluded = $state(false);
  let showResultItems = $state(false);

  let pairs = $state.raw<HardlinkRow[]>([]);
  let pairsTotal = $state(0);
  let excluded = $state.raw<HardlinkExcluded[]>([]);
  let excludedTotal = $state(0);

  const summary = $derived(handle?.summary ?? null);
  const ready = $derived(summary !== null && canExecuteHardlink(summary, typed, understood));
  const extra = $derived(summary ? extraHardlinkWarnings(summary) : []);
  const bulkMismatch = $derived(typed.trim() !== '' && summary?.bulk != null && !ready);
  const blocked = $derived(summary !== null && summary.syncDiscoveryIncomplete && !summary.dryRun);

  $effect(() => {
    const scanId = results.scanId;
    if (scanId === null) return;
    let stale = false;
    // Only a new scan recomputes the preview; the picks are read untracked so a replan after
    // an execution cannot replace the result with a new preview.
    untrack(() => api.duplicatesHardlinkPreview(scanId, picks)).then(
      (h) => {
        if (stale) return;
        handle = h;
        phase = 'preview';
      },
      (e: unknown) => {
        if (!stale) error = e;
      },
    );
    return () => {
      stale = true;
    };
  });

  async function loadPairs(reset: boolean) {
    if (!handle) return;
    try {
      const page = await api.hardlinkPreviewItems(
        handle.previewId,
        reset ? 0 : pairs.length,
        PAGE_SIZE,
      );
      pairs = reset ? page.items : [...pairs, ...page.items];
      pairsTotal = page.total;
    } catch (e) {
      error = e;
    }
  }

  async function loadExcluded(reset: boolean) {
    if (!handle) return;
    try {
      const page = await api.hardlinkPreviewExcluded(
        handle.previewId,
        reset ? 0 : excluded.length,
        PAGE_SIZE,
      );
      excluded = reset ? page.items : [...excluded, ...page.items];
      excludedTotal = page.total;
    } catch (e) {
      error = e;
    }
  }

  function togglePairs() {
    showPairs = !showPairs;
    if (showPairs && pairs.length === 0) void loadPairs(true);
  }

  function toggleExcluded() {
    showExcluded = !showExcluded;
    if (showExcluded && excluded.length === 0) void loadExcluded(true);
  }

  function onEvent(event: ActionEvent) {
    if (event.kind === 'progress') progress = event.progress;
    else if (event.kind === 'finished') {
      outcome = event.summary;
      phase = 'done';
      onfinished?.(event.summary);
    } else {
      error = event.error;
      phase = 'done';
    }
  }

  async function run() {
    if (!handle || !summary || !ready) return;
    error = null;
    phase = 'running';
    try {
      await api.hardlinkExecute(handle.previewId, hardlinkConfirmation(summary, typed), onEvent);
    } catch (e) {
      error = e;
      phase = 'preview';
    }
  }

  async function cancel() {
    cancelling = true;
    await api.hardlinkCancel();
  }

  function openHistory() {
    view.show('history');
    onclose();
  }

  function onkeydown(e: KeyboardEvent) {
    if (e.key === 'Escape' && phase !== 'running') onclose();
  }
</script>

<svelte:window {onkeydown} />

<div class="backdrop">
  <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="hardlink-title">
    <h2 id="hardlink-title">
      {phase === 'done' ? t('duplicates.hardlink.resultHeading') : t('duplicates.hardlink.heading')}
    </h2>

    {#if summary?.dryRun || outcome?.dryRun}
      <p class="dryrun" role="status">
        {phase === 'done' ? t('actions.result.dryRunBanner') : t('actions.dryRunBanner')}
        <span class="sub">{t('actions.dryRunNotice')}</span>
      </p>
    {/if}

    {#if error}
      <ErrorBanner {error} ondismiss={() => (error = null)} />
    {/if}

    {#if phase === 'loading'}
      {#if !error}<p class="muted">{t('actions.loading')}</p>{/if}
      <div class="buttons">
        <button type="button" onclick={onclose}>{t('actions.close')}</button>
      </div>
    {:else if phase === 'preview' && summary && handle}
      <p class="muted">{t('duplicates.hardlink.intro')}</p>

      <section class="warn-box" aria-labelledby="hl-warn-title">
        <h3 id="hl-warn-title">{t('duplicates.hardlink.warningsHeading')}</h3>
        <ol>
          {#each REQUIRED_HARDLINK_WARNINGS as w (w)}
            {@const m = hardlinkWarningMessage(w)}
            <li>{t(m.key, m.params)}</li>
          {/each}
        </ol>
        {#each extra as w (w)}
          {@const m = hardlinkWarningMessage(w)}
          <p class="extra">{t(m.key, m.params)}</p>
        {/each}
      </section>

      <section aria-label={t('duplicates.hardlink.summaryHeading')}>
        <div class="hero">
          <span class="hero-label">{t('actions.freedWhenEmptied')}</span>
          <span class="hero-number">{fmt.bytes(summary.freed)}</span>
          <span class="muted">{t('duplicates.hardlink.freedHint')}</span>
        </div>
        <dl class="facts">
          <dt>{t('duplicates.hardlink.pairs')}</dt>
          <dd>{fmt.number(summary.items)}</dd>
          <dt>{t('actions.logicalSize')}</dt>
          <dd>{fmt.bytes(summary.logical)}</dd>
        </dl>
        <p class="muted">{t('duplicates.hardlink.safeguards')}</p>
      </section>

      {#if summary.excluded.length > 0}
        <section>
          <h3>{t('duplicates.hardlink.excludedHeading')}</h3>
          <p class="muted">{t('duplicates.hardlink.excludedNote')}</p>
          <ul class="plain">
            {#each summary.excluded as x (x.reason)}
              {@const m = codeMessage('hardlink.exclude', x.reason)}
              <li>{t(m.key, m.params)}: {fmt.number(x.items)}</li>
            {/each}
          </ul>
          <button type="button" class="link" aria-expanded={showExcluded} onclick={toggleExcluded}>
            {showExcluded ? t('actions.hide') : t('actions.show')}
          </button>
          {#if showExcluded}
            <ul class="rows">
              {#each excluded as x (`${x.keep}:${x.node}`)}
                <li use:itemMenu={{ scanId: results.scanId, node: x.node }}>
                  <span class="path" title={x.path}>{x.path || `#${x.node}`}</span>
                  <span class="why">
                    {#each hardlinkExcludedMessages(x) as m, i (i)}
                      {#if i > 0}<span aria-hidden="true"> · </span>{/if}{t(m.key, m.params)}
                    {/each}
                    {#if x.onKeep}<em>({t('duplicates.hardlink.onKeep')})</em>{/if}
                  </span>
                </li>
              {/each}
            </ul>
            {#if excluded.length < excludedTotal}
              <button type="button" onclick={() => void loadExcluded(false)}>
                {t('actions.showMore', { count: fmt.number(excludedTotal - excluded.length) })}
              </button>
            {/if}
          {/if}
        </section>
      {/if}

      <section>
        <h3>{t('duplicates.hardlink.pairsHeading', { count: fmt.number(summary.items) })}</h3>
        <button type="button" class="link" aria-expanded={showPairs} onclick={togglePairs}>
          {showPairs ? t('actions.hide') : t('actions.show')}
        </button>
        {#if showPairs}
          <ul class="rows">
            {#each pairs as r (`${r.keep}:${r.node}`)}
              <li use:itemMenu={{ scanId: results.scanId, node: r.node }}>
                <span class="path" title={r.path}>{r.path}</span>
                <span class="why">
                  {t('duplicates.hardlink.linkTo', { path: r.keepPath })}
                </span>
                <span class="num">{fmt.bytes(r.freed)}</span>
              </li>
            {/each}
          </ul>
          {#if pairs.length < pairsTotal}
            <button type="button" onclick={() => void loadPairs(false)}>
              {t('actions.showMore', { count: fmt.number(pairsTotal - pairs.length) })}
            </button>
          {/if}
        {/if}
      </section>

      {#if summary.bulk}
        <section class="bulk">
          <h3>{t('actions.bulk.title')}</h3>
          <p>
            {t('actions.bulk.prompt', {
              files: fmt.number(summary.bulk.files),
              size: fmt.bytes(summary.bulk.logical),
            })}
          </p>
          <label class="typed">
            <span>{t('actions.bulk.label')}</span>
            <input
              type="text"
              inputmode="numeric"
              bind:value={typed}
              autocomplete="off"
              spellcheck="false"
              aria-invalid={bulkMismatch}
              aria-describedby="hl-bulk-hint"
            />
          </label>
          <p id="hl-bulk-hint" class="muted">
            {t('actions.bulk.expected', { expected: summary.bulk.expected })}
            {#if bulkMismatch}
              <span class="bad">{t('actions.bulk.mismatch')}</span>
            {/if}
          </p>
        </section>
      {/if}

      {#if blocked}
        <p class="notice warn" role="alert">{t('actions.syncBlocked')}</p>
      {/if}

      <label class="check ack">
        <input type="checkbox" bind:checked={understood} />
        <span>{t('duplicates.hardlink.ack')}</span>
      </label>

      <div class="buttons">
        <button type="button" onclick={onclose}>{t('actions.back')}</button>
        <button
          type="button"
          class="primary"
          class:dry={summary.dryRun}
          disabled={!ready}
          onclick={run}
        >
          {summary.dryRun ? t('actions.executeDry') : t('duplicates.hardlink.execute')}
        </button>
      </div>
    {:else if phase === 'running'}
      <section class="progress">
        <p role="status">
          {progress
            ? t('actions.progress', {
                done: fmt.number(progress.done),
                total: fmt.number(progress.total),
              })
            : t('actions.starting')}
        </p>
        {#if progress}
          <progress max={Math.max(1, progress.total)} value={progress.done}></progress>
          <p class="muted">
            {summary?.dryRun
              ? t('actions.progress.countsDry', {
                  simulated: fmt.number(progress.simulated),
                  skipped: fmt.number(progress.skipped),
                  failed: fmt.number(progress.failed),
                })
              : t('actions.progress.counts', {
                  succeeded: fmt.number(progress.succeeded),
                  skipped: fmt.number(progress.skipped),
                  failed: fmt.number(progress.failed),
                })}
          </p>
        {/if}
        <p class="muted">{t('duplicates.hardlink.cancelHint')}</p>
      </section>
      <div class="buttons">
        <button type="button" disabled={cancelling} onclick={cancel}>
          {cancelling ? t('actions.cancelling') : t('actions.cancel')}
        </button>
      </div>
    {:else if phase === 'done'}
      {#if outcome}
        <p role="status" class="strong">{t(`actions.status.${outcome.status}` as MessageKey)}</p>
        <table class="tally">
          <tbody>
            {#each resultRows(outcome) as r (r.key)}
              <tr class="r-{r.key}">
                <th scope="row">{t(`actions.result.${r.key}` as MessageKey)}</th>
                <td>{fmt.number(r.items)}</td>
                <td>{fmt.bytes(r.logical)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
        {#if outcome.recycledNeedsEmptying}
          <p class="notice">{t('duplicates.hardlink.emptyBin')}</p>
        {/if}
        {#if !outcome.journalComplete}
          <p class="notice warn">{t('actions.result.journalIncomplete')}</p>
        {/if}
        {#if handle && outcome.simulated.items + outcome.succeeded.items + outcome.skipped.items + outcome.failed.items + outcome.notRun.items > 0}
          <button
            type="button"
            class="link"
            aria-expanded={showResultItems}
            onclick={() => (showResultItems = !showResultItems)}
          >
            {showResultItems ? t('actions.result.hideItems') : t('actions.result.showItems')}
          </button>
          {#if showResultItems}
            <ResultItems previewId={handle.previewId} kind="hardlink" />
          {/if}
        {/if}
      {/if}
      <div class="buttons">
        {#if outcome?.operation}
          <button type="button" onclick={openHistory}>{t('actions.result.viewHistory')}</button>
        {/if}
        <button type="button" class="primary" onclick={onclose}>{t('actions.close')}</button>
      </div>
    {/if}
  </div>
</div>

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    background: rgb(0 0 0 / 50%);
    z-index: 10;
  }
  .dialog {
    width: min(60rem, 96vw);
    max-height: 94vh;
    overflow: auto;
    padding: 1rem 1.5rem;
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    display: flex;
    flex-direction: column;
    gap: 0.6rem;
  }
  h2,
  h3 {
    margin: 0.2rem 0 0;
  }
  h3 {
    font-size: 1rem;
  }
  section {
    display: flex;
    flex-direction: column;
    gap: 0.3rem;
  }
  .dryrun {
    position: sticky;
    top: -1rem;
    z-index: 1;
    margin: 0;
    padding: 0.5rem 0.75rem;
    font-size: 1.1rem;
    font-weight: 700;
    color: #1b1f24;
    background: #fde68a;
    border: 2px dashed #b45309;
    border-radius: var(--radius);
  }
  .dryrun .sub {
    display: block;
    font-size: 0.85rem;
    font-weight: 400;
  }
  .warn-box {
    padding: 0.7rem 0.9rem;
    border: 2px solid #d97706;
    border-radius: var(--radius);
    background: var(--surface);
  }
  .warn-box h3 {
    margin: 0;
    font-size: 1.05rem;
  }
  .warn-box ol {
    margin: 0.2rem 0;
    padding-left: 1.4rem;
    font-weight: 600;
  }
  .warn-box li + li {
    margin-top: 0.25rem;
  }
  .extra {
    margin: 0;
    padding-left: 0.6rem;
    border-left: 4px solid #d97706;
  }
  .hero {
    display: flex;
    flex-direction: column;
    padding: 0.5rem 0.9rem;
    background: var(--surface);
    border: 1px solid var(--border);
    border-left: 4px solid #16a34a;
    border-radius: var(--radius);
  }
  .hero-label {
    font-weight: 600;
  }
  .hero-number {
    font-size: 2rem;
    font-weight: 700;
    font-variant-numeric: tabular-nums;
  }
  .facts {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 0.2rem 1rem;
    margin: 0.4rem 0 0;
  }
  .facts dd {
    margin: 0;
    font-variant-numeric: tabular-nums;
  }
  .plain {
    margin: 0;
    padding-left: 1.25rem;
  }
  .rows {
    margin: 0;
    padding: 0;
    list-style: none;
    max-height: 16rem;
    overflow: auto;
  }
  .rows li {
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
  .why {
    opacity: 0.8;
    font-size: 0.85rem;
  }
  .num {
    font-variant-numeric: tabular-nums;
  }
  .bad {
    color: var(--danger-fg);
  }
  .bulk {
    padding: 0.6rem 0.75rem;
    border: 1px solid var(--border);
    border-left: 4px solid var(--accent);
    border-radius: var(--radius);
    background: var(--surface);
  }
  .bulk p {
    margin: 0;
  }
  .check,
  .typed {
    display: flex;
    gap: 0.5rem;
    align-items: center;
    flex-wrap: wrap;
  }
  .ack {
    font-weight: 600;
  }
  .typed input {
    width: 10rem;
    font-variant-numeric: tabular-nums;
  }
  .notice {
    margin: 0;
    padding: 0.4rem 0.6rem;
    border-left: 4px solid var(--accent);
    background: var(--surface);
  }
  .notice.warn {
    border-left-color: #d97706;
  }
  .muted {
    margin: 0;
    opacity: 0.75;
    font-size: 0.85rem;
  }
  .strong {
    margin: 0;
    font-weight: 600;
  }
  .tally {
    border-collapse: collapse;
    width: max-content;
    font-variant-numeric: tabular-nums;
  }
  .tally th {
    text-align: left;
    padding: 0.15rem 1.5rem 0.15rem 0;
    font-weight: 500;
  }
  .tally td {
    padding: 0.15rem 1rem 0.15rem 0;
    text-align: right;
  }
  .r-failed td,
  .r-failed th {
    color: var(--danger-fg);
  }
  .link {
    align-self: flex-start;
    padding: 0;
    border: 0;
    background: none;
    color: var(--accent);
    font: inherit;
    cursor: pointer;
  }
  .buttons {
    display: flex;
    justify-content: flex-end;
    gap: 0.5rem;
    position: sticky;
    bottom: -1rem;
    padding: 0.5rem 0;
    background: var(--bg);
  }
  .primary.dry:not(:disabled) {
    background: #fde68a;
    color: #1b1f24;
    border-color: #b45309;
  }
  progress {
    width: 100%;
  }
</style>
