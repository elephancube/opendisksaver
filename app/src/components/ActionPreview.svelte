<script lang="ts">
  import { untrack } from 'svelte';
  import {
    api,
    type ExecProgress,
    type ExecutionSummary,
    type PreviewHandle,
    type VolumeBin,
  } from '../lib/api';
  import { fmt, t, type MessageKey } from '../lib/i18n/index.svelte';
  import {
    binFill,
    canExecute,
    codeMessage,
    executionBlocked,
    listedWarnings,
    notRecyclableMessage,
    resultRows,
    typedConfirmation,
    volumeLead,
    volumeName,
    warningMessage,
  } from '../lib/preview';
  import { results } from '../lib/stores/results.svelte';
  import { selection } from '../lib/stores/selection.svelte';
  import { view } from '../lib/stores/view.svelte';
  import ErrorBanner from './ErrorBanner.svelte';
  import ExcludedList from './ExcludedList.svelte';
  import PreviewItems from './PreviewItems.svelte';
  import ResultItems from './ResultItems.svelte';

  /**
   * Preview → confirm → execute → result screen for the Recycle Bin action (spec 10.1, 12.5).
   * Shown as a large modal over the results view. The backend re-validates everything on
   * execute; this view never decides what is allowed.
   */
  let {
    onclose,
    load,
    onfinished,
  }: {
    onclose: () => void;
    /**
     * Creates the preview instead of using the picked selection (the duplicates screen
     * sends its keep/remove pairs). The backend still validates and re-validates everything.
     */
    load?: (scanId: number) => Promise<PreviewHandle>;
    /** Called when an execution finished (real or dry run). */
    onfinished?: (outcome: ExecutionSummary) => void;
  } = $props();

  type Phase = 'loading' | 'preview' | 'running' | 'done';
  let phase = $state<Phase>('loading');
  let handle = $state.raw<PreviewHandle | null>(null);
  let error = $state<unknown>(null);
  /** Per-operation opt-ins: never persisted, reset with every new preview. */
  let typed = $state('');
  let permanent = $state(false);
  let progress = $state.raw<ExecProgress | null>(null);
  let outcome = $state.raw<ExecutionSummary | null>(null);
  let cancelling = $state(false);
  let showExcluded = $state(false);
  let showResultItems = $state(false);

  const summary = $derived(handle?.summary ?? null);
  const ready = $derived(summary !== null && canExecute(summary, typed));
  const warnings = $derived(summary ? listedWarnings(summary) : []);
  const bulkMismatch = $derived(typed.trim() !== '' && !ready && summary?.bulk != null);

  $effect(() => {
    const scanId = results.scanId;
    if (scanId === null) return;
    let stale = false;
    // Only a new scan recomputes the preview. The selection (cleared once an action ran) and
    // the caller's picks are read untracked, or the result would be replaced by a new preview.
    untrack(() =>
      load ? load(scanId) : api.actionPreview(scanId, selection.toSelection(scanId)),
    ).then(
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

  async function run() {
    if (!handle || !summary || !ready) return;
    error = null;
    phase = 'running';
    try {
      await api.actionExecute(
        handle.previewId,
        typedConfirmation(summary, typed),
        summary.permanentDeleteOffered && permanent,
        (event) => {
          if (event.kind === 'progress') progress = event.progress;
          else if (event.kind === 'finished') {
            outcome = event.summary;
            phase = 'done';
            selection.acted();
            onfinished?.(event.summary);
          } else {
            error = event.error;
            phase = 'done';
          }
        },
      );
    } catch (e) {
      error = e;
      phase = 'preview';
    }
  }

  async function cancel() {
    cancelling = true;
    await api.actionCancel();
  }

  function openHistory() {
    view.show('history');
    onclose();
  }

  function onkeydown(e: KeyboardEvent) {
    if (e.key === 'Escape' && phase !== 'running') onclose();
  }

  function binText(bin: VolumeBin) {
    return {
      capacity:
        bin.capacity === null
          ? t('actions.volume.capacityUnknown')
          : t('actions.volume.capacity', { size: fmt.bytes(bin.capacity) }),
      used:
        bin.used === null
          ? t('actions.volume.usedUnknown')
          : t('actions.volume.used', { size: fmt.bytes(bin.used) }),
    };
  }
</script>

<svelte:window {onkeydown} />

<div class="backdrop">
  <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="action-title">
    <h2 id="action-title">
      {phase === 'done' ? t('actions.result.heading') : t('actions.previewHeading')}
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
      <p class="muted">{t('actions.previewIntro')}</p>

      <section aria-label={t('actions.items')}>
        <div class="hero">
          <span class="hero-label">{t('actions.freedWhenEmptied')}</span>
          <span class="hero-number">{fmt.bytes(summary.freedWhenEmptied)}</span>
          <span class="muted">{t('actions.freedHint')}</span>
        </div>
        <dl class="facts">
          <dt>{t('actions.items')}</dt>
          <dd>{fmt.number(summary.items)}</dd>
          <dt>{t('actions.files')}</dt>
          <dd>{fmt.number(summary.files)}</dd>
          <dt>{t('actions.dirs')}</dt>
          <dd>{fmt.number(summary.dirs)}</dd>
          <dt>{t('actions.logicalSize')}</dt>
          <dd>{fmt.bytes(summary.logical)}</dd>
          <dt>{t('actions.allocatedSize')}</dt>
          <dd>{fmt.bytes(summary.allocated)}</dd>
          {#if summary.notRecyclableItems > 0}
            <dt>{t('actions.notRecyclable')}</dt>
            <dd>
              {fmt.number(summary.notRecyclableItems)} ({fmt.bytes(summary.notRecyclableLogical)})
            </dd>
          {/if}
        </dl>
        {#if summary.merged > 0}
          <p class="muted">{t('actions.merged', { count: fmt.number(summary.merged) })}</p>
        {/if}
      </section>

      {#if summary.volumes.length > 0}
        <section>
          <h3>{t('actions.volumes.heading')}</h3>
          <ul class="volumes">
            {#each summary.volumes as v (v.bin.volume)}
              {@const txt = binText(v.bin)}
              {@const fill = binFill(v.bin)}
              <li>
                <strong title={v.bin.volume}>{volumeName(v.bin.volume, v.bin.mountPath)}</strong>
                {#if v.noBin !== null}
                  <span>{t('actions.volume.noBin')}</span>
                {:else}
                  <span>{txt.capacity}</span>
                  <span>{txt.used}</span>
                  {#if fill !== null}
                    <meter value={fill} min="0" max="1" low="0.7" high="0.9" optimum="0"></meter>
                  {/if}
                  <span>
                    {t('actions.volume.fit', {
                      count: fmt.number(v.recyclableItems),
                      size: fmt.bytes(v.recyclableBytes),
                    })}
                  </span>
                {/if}
                {#if v.overflowItems > 0}
                  <span class="bad">
                    {t('actions.volume.overflow', {
                      count: fmt.number(v.overflowItems),
                      size: fmt.bytes(v.overflowBytes),
                    })}
                  </span>
                {/if}
                {#if v.otherItems > 0}
                  <span class="bad">
                    {t('actions.volume.other', {
                      count: fmt.number(v.otherItems),
                      size: fmt.bytes(v.otherBytes),
                    })}
                  </span>
                {/if}
                {#if v.bin.nukeOnDelete}
                  <span class="bad">{t('actions.volume.nuke')}</span>
                {/if}
              </li>
            {/each}
          </ul>
        </section>
      {/if}

      {#if warnings.length > 0}
        <section>
          <h3>{t('actions.warnings.heading')}</h3>
          <ul class="warnings">
            {#each warnings as w, i (i)}
              {@const m = warningMessage(w, fmt)}
              <li>{t(m.key, m.params)}</li>
            {/each}
          </ul>
        </section>
      {/if}

      {#if summary.notRecyclableByReason.length > 0}
        <section>
          <h3>{t('actions.notRecyclableHeading')}</h3>
          <ul class="plain">
            {#each summary.notRecyclableByReason as n (n.reason)}
              <li>
                {t(notRecyclableMessage(n.reason).key)}: {fmt.number(n.items)}
                ({fmt.bytes(n.logical)})
              </li>
            {/each}
          </ul>
        </section>
      {/if}

      {#if summary.excluded > 0}
        <section>
          <h3>{t('actions.excluded', { count: fmt.number(summary.excluded) })}</h3>
          <p class="muted">{t('actions.excludedNote')}</p>
          <ul class="plain">
            {#each summary.excludedByReason as x (x.reason)}
              {@const m = codeMessage('actions.exclude', x.reason)}
              <li>{t(m.key, m.params)}: {fmt.number(x.items)}</li>
            {/each}
          </ul>
          <button
            type="button"
            class="link"
            aria-expanded={showExcluded}
            onclick={() => (showExcluded = !showExcluded)}
          >
            {showExcluded ? t('actions.hide') : t('actions.show')}
          </button>
          {#if showExcluded}
            <ExcludedList previewId={handle.previewId} />
          {/if}
        </section>
      {/if}

      <section>
        <h3>{t('actions.itemsHeading')} ({fmt.number(summary.items)})</h3>
        <PreviewItems
          previewId={handle.previewId}
          hasNotRecyclable={summary.notRecyclableItems > 0}
        />
      </section>

      {#if summary.permanentDeleteOffered}
        <section class="permanent">
          <h3>{t('actions.permanent.title')}</h3>
          <label class="check">
            <input type="checkbox" bind:checked={permanent} />
            <span>
              {t('actions.permanentConsent', {
                count: fmt.number(summary.notRecyclableItems),
                size: fmt.bytes(summary.notRecyclableLogical),
              })}
            </span>
          </label>
          <p class="irreversible" role={permanent ? 'alert' : undefined}>
            {t('actions.permanent.warning')}
          </p>
          {#if !permanent}
            <p class="muted">{t('actions.permanent.off')}</p>
          {/if}
        </section>
      {/if}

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
              aria-describedby="bulk-hint"
            />
          </label>
          <p id="bulk-hint" class="muted">
            {t('actions.bulk.expected', { expected: summary.bulk.expected })}
            {#if bulkMismatch}
              <span class="bad">{t('actions.bulk.mismatch')}</span>
            {/if}
          </p>
        </section>
      {/if}

      {#if executionBlocked(summary)}
        <p class="notice warn" role="alert">{t('actions.syncBlocked')}</p>
      {/if}

      <div class="buttons">
        <button type="button" onclick={onclose}>{t('actions.back')}</button>
        <button
          type="button"
          class="primary"
          class:dry={summary.dryRun}
          disabled={!ready}
          onclick={run}
        >
          {summary.dryRun ? t('actions.executeDry') : t('actions.execute')}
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
          <p class="muted">
            {t('actions.progress.batch', {
              batch: fmt.number(progress.batch),
              batches: fmt.number(progress.batches),
            })}
          </p>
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
        <p class="muted">{t('actions.progress.cancelHint')}</p>
      </section>
      <div class="buttons">
        <button type="button" disabled={cancelling} onclick={cancel}>
          {cancelling ? t('actions.cancelling') : t('actions.cancel')}
        </button>
      </div>
    {:else if phase === 'done'}
      {#if outcome}
        <p role="status" class="strong">{t(`actions.status.${outcome.status}` as MessageKey)}</p>
        {#if outcome.stop}
          {@const m = codeMessage('actions.stop', outcome.stop.kind)}
          <p class="notice">{t(m.key, m.params)}</p>
        {/if}
        <table class="tally">
          <tbody>
            {#each resultRows(outcome) as r (r.key)}
              <tr class="r-{r.key}">
                <th scope="row">{t(`actions.result.${r.key}` as MessageKey)}</th>
                <td>{fmt.number(r.items)}</td>
                <td>{fmt.bytes(r.logical)}</td>
              </tr>
            {/each}
            {#if outcome.deletedPermanently.items > 0}
              <tr>
                <th scope="row">{t('actions.result.deletedPermanently')}</th>
                <td>{fmt.number(outcome.deletedPermanently.items)}</td>
                <td>{fmt.bytes(outcome.deletedPermanently.logical)}</td>
              </tr>
            {/if}
          </tbody>
        </table>
        {#if outcome.skippedByReason.length > 0}
          <h3>{t('actions.result.skippedHeading')}</h3>
          <ul class="plain">
            {#each outcome.skippedByReason as s (s.reason)}
              {@const m = codeMessage('actions.skip', s.reason)}
              <li>{t(m.key, m.params)}: {fmt.number(s.items)}</li>
            {/each}
          </ul>
        {/if}
        {#if outcome.space.length > 0}
          <h3>{t('actions.result.spaceHeading')}</h3>
          <ul class="plain">
            {#each outcome.space as sp (sp.volume)}
              <li>
                {#if sp.before !== null && sp.after !== null}
                  {t('actions.result.spaceRow', {
                    volume: volumeLead(sp.volume, sp.mountPath),
                    before: fmt.bytes(sp.before),
                    after: fmt.bytes(sp.after),
                  })}
                {:else}
                  {t('actions.result.spaceUnknown', {
                    volume: volumeLead(sp.volume, sp.mountPath),
                  })}
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
        {#if outcome.deletedNotRecycled.items > 0}
          <p class="notice warn" role="alert">
            {t('actions.result.deletedNotRecycled', {
              count: fmt.number(outcome.deletedNotRecycled.items),
              size: fmt.bytes(outcome.deletedNotRecycled.logical),
            })}
          </p>
        {/if}
        {#if outcome.recycledNeedsEmptying}
          <p class="notice">{t('actions.result.emptyBin')}</p>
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
            <ResultItems previewId={handle.previewId} />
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
  .volumes {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .volumes li {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.2rem 1rem;
    padding: 0.3rem 0;
    border-bottom: 1px solid var(--border);
  }
  meter {
    width: 8rem;
  }
  .bad {
    color: var(--danger-fg);
  }
  .warnings {
    margin: 0;
    padding: 0.4rem 0.6rem 0.4rem 1.6rem;
    border-left: 4px solid #d97706;
    background: var(--surface);
  }
  .plain {
    margin: 0;
    padding-left: 1.25rem;
  }
  .permanent {
    padding: 0.6rem 0.75rem;
    border: 2px solid var(--danger-fg);
    border-radius: var(--radius);
    background: var(--danger-bg);
  }
  .irreversible {
    margin: 0;
    font-weight: 600;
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
