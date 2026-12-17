<script lang="ts">
  import {
    api,
    type ExecProgress,
    type ExecutionSummary,
    type PreviewHandle,
    type PreviewRow,
    type PreviewWarning,
  } from '../lib/api';
  import en from '../lib/i18n/locales/en.json';
  import { fmt, t, type MessageKey } from '../lib/i18n/index.svelte';
  import { results } from '../lib/stores/results.svelte';
  import { selection } from '../lib/stores/selection.svelte';
  import ErrorBanner from './ErrorBanner.svelte';

  /**
   * Minimal preview → confirm → execute → result dialog for the Recycle Bin action (spec 10.1).
   * The polished preview screen is plan M3-10.
   */
  let { onclose }: { onclose: () => void } = $props();

  const ROWS = 50;

  type Phase = 'loading' | 'preview' | 'running' | 'done';
  let phase = $state<Phase>('loading');
  let handle = $state.raw<PreviewHandle | null>(null);
  let rows = $state.raw<PreviewRow[]>([]);
  let error = $state<unknown>(null);
  let typed = $state('');
  let permanent = $state(false);
  let progress = $state.raw<ExecProgress | null>(null);
  let outcome = $state.raw<ExecutionSummary | null>(null);
  let cancelling = $state(false);

  const summary = $derived(handle?.summary ?? null);
  const canExecute = $derived(
    summary !== null && summary.items > 0 && (summary.bulk === null || typed.trim() !== ''),
  );

  $effect(() => {
    const scanId = results.scanId;
    if (scanId === null) return;
    let stale = false;
    api.actionPreview(scanId, selection.toSelection(scanId)).then(
      async (h) => {
        if (stale) return;
        handle = h;
        phase = 'preview';
        const page = await api.actionPreviewItems(h.previewId, 'all', 0, ROWS);
        if (!stale) rows = page.items;
      },
      (e: unknown) => {
        if (!stale) error = e;
      },
    );
    return () => {
      stale = true;
    };
  });

  /** `key` if it exists, else null (unknown backend codes are shown raw). */
  function known(key: string): MessageKey | null {
    return key in en ? (key as MessageKey) : null;
  }

  function label(prefix: string, code: string): string {
    const key = known(`${prefix}.${code}`);
    return key ? t(key) : code;
  }

  function warningText(w: PreviewWarning): string {
    const key = `actions.warning.${w.kind}` as MessageKey;
    switch (w.kind) {
      case 'notRecyclable':
      case 'overflow':
        return t(key, { count: fmt.number(w.items), size: fmt.bytes(w.logical) });
      case 'hardlinks':
      case 'syncItemsExcluded':
      case 'manualPicks':
        return t(key, { count: fmt.number(w.items) });
      default:
        return t(key);
    }
  }

  async function run() {
    if (!handle) return;
    error = null;
    phase = 'running';
    try {
      await api.actionExecute(
        handle.previewId,
        summary?.bulk ? typed : null,
        permanent,
        (event) => {
          if (event.kind === 'progress') progress = event.progress;
          else if (event.kind === 'finished') {
            outcome = event.summary;
            phase = 'done';
            selection.acted();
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
</script>

<div class="backdrop">
  <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="action-title">
    <h3 id="action-title">{t('actions.title')}</h3>
    {#if error}
      <ErrorBanner {error} ondismiss={() => (error = null)} />
    {/if}

    {#if phase === 'loading'}
      {#if !error}<p class="muted">{t('actions.loading')}</p>{/if}
    {:else if phase === 'preview' && summary}
      {#if summary.dryRun}
        <p class="notice" role="status">{t('actions.dryRunNotice')}</p>
      {/if}
      <dl class="facts">
        <dt>{t('actions.items')}</dt>
        <dd>{fmt.number(summary.items)} ({t('actions.fileCount', { count: summary.files })})</dd>
        <dt>{t('actions.size')}</dt>
        <dd>{fmt.bytes(summary.logical)}</dd>
        <dt>{t('actions.freedWhenEmptied')}</dt>
        <dd>{fmt.bytes(summary.freedWhenEmptied)}</dd>
        {#if summary.notRecyclableItems > 0}
          <dt>{t('actions.notRecyclable')}</dt>
          <dd>
            {fmt.number(summary.notRecyclableItems)} ({fmt.bytes(summary.notRecyclableLogical)})
          </dd>
        {/if}
      </dl>

      {#if summary.warnings.length > 0}
        <ul class="warnings">
          {#each summary.warnings as w, i (i)}
            <li>{warningText(w)}</li>
          {/each}
        </ul>
      {/if}

      {#if summary.excludedByReason.length > 0}
        <h4>{t('actions.excluded', { count: fmt.number(summary.excluded) })}</h4>
        <ul class="list">
          {#each summary.excludedByReason as x (x.reason)}
            <li>{label('actions.exclude', x.reason)}: {fmt.number(x.items)}</li>
          {/each}
        </ul>
      {/if}

      {#if rows.length > 0}
        <h4>{t('actions.itemsHeading')}</h4>
        <ul class="list rows">
          {#each rows as r (r.node)}
            <li>
              <span class="path" title={r.path}>{r.isDir ? '📁' : '📄'} {r.path}</span>
              {#if r.recyclability.kind === 'notRecyclable'}
                <span class="tag">{t('actions.notRecyclableTag')}</span>
              {/if}
              <span class="num">{fmt.bytes(r.logical)}</span>
            </li>
          {/each}
          {#if summary.items > rows.length}
            <li class="muted">
              {t('actions.moreItems', { count: fmt.number(summary.items - rows.length) })}
            </li>
          {/if}
        </ul>
      {/if}

      {#if summary.permanentDeleteOffered}
        <label class="check danger">
          <input type="checkbox" bind:checked={permanent} />
          {t('actions.permanentConsent')}
        </label>
      {/if}

      {#if summary.bulk}
        <label class="typed">
          {t('actions.bulkPrompt', { expected: summary.bulk.expected })}
          <input type="text" bind:value={typed} autocomplete="off" spellcheck="false" />
        </label>
      {/if}

      <div class="buttons">
        <button type="button" onclick={onclose}>{t('actions.close')}</button>
        <button type="button" class="primary" disabled={!canExecute} onclick={run}>
          {summary.dryRun ? t('actions.executeDry') : t('actions.execute')}
        </button>
      </div>
    {:else if phase === 'running'}
      <p role="status">
        {progress
          ? t('actions.progress', {
              done: fmt.number(progress.done),
              total: fmt.number(progress.total),
            })
          : t('actions.starting')}
      </p>
      {#if progress && progress.total > 0}
        <progress max={progress.total} value={progress.done}></progress>
      {/if}
      <div class="buttons">
        <button type="button" disabled={cancelling} onclick={cancel}>
          {cancelling ? t('actions.cancelling') : t('actions.cancel')}
        </button>
      </div>
    {:else if phase === 'done'}
      {#if outcome}
        <p role="status" class="strong">{t(`actions.status.${outcome.status}` as MessageKey)}</p>
        {#if outcome.stop}
          <p class="notice">{label('actions.stop', outcome.stop.kind)}</p>
        {/if}
        <dl class="facts">
          {#if outcome.dryRun}
            <dt>{t('actions.result.simulated')}</dt>
            <dd>{fmt.number(outcome.simulated.items)} ({fmt.bytes(outcome.simulated.logical)})</dd>
          {:else}
            <dt>{t('actions.result.succeeded')}</dt>
            <dd>
              {fmt.number(outcome.succeeded.items)} ({fmt.bytes(outcome.succeeded.logical)})
            </dd>
            {#if outcome.deletedPermanently.items > 0}
              <dt>{t('actions.result.deletedPermanently')}</dt>
              <dd>{fmt.number(outcome.deletedPermanently.items)}</dd>
            {/if}
          {/if}
          <dt>{t('actions.result.skipped')}</dt>
          <dd>{fmt.number(outcome.skipped.items)}</dd>
          <dt>{t('actions.result.failed')}</dt>
          <dd>{fmt.number(outcome.failed.items)}</dd>
          {#if outcome.notRun.items > 0}
            <dt>{t('actions.result.notRun')}</dt>
            <dd>{fmt.number(outcome.notRun.items)}</dd>
          {/if}
        </dl>
        {#if outcome.skippedByReason.length > 0}
          <h4>{t('actions.result.skippedHeading')}</h4>
          <ul class="list">
            {#each outcome.skippedByReason as s (s.reason)}
              <li>{label('actions.skip', s.reason)}: {fmt.number(s.items)}</li>
            {/each}
          </ul>
        {/if}
        {#each outcome.space as sp (sp.volume)}
          {#if sp.before !== null && sp.after !== null}
            <p class="muted">
              {t('actions.result.space', {
                before: fmt.bytes(sp.before),
                after: fmt.bytes(sp.after),
              })}
            </p>
          {/if}
        {/each}
        {#if outcome.recycledNeedsEmptying}
          <p class="notice">{t('actions.result.emptyBin')}</p>
        {/if}
        {#if !outcome.journalComplete}
          <p class="notice">{t('actions.result.journalIncomplete')}</p>
        {/if}
      {/if}
      <div class="buttons">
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
    background: rgb(0 0 0 / 40%);
    z-index: 10;
  }
  .dialog {
    width: min(44rem, 92vw);
    max-height: 86vh;
    overflow: auto;
    padding: 1rem 1.25rem;
    background: var(--bg, var(--surface));
    border: 1px solid var(--border);
    border-radius: var(--radius);
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
  }
  h3,
  h4 {
    margin: 0.25rem 0 0;
  }
  .facts {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 0.2rem 1rem;
    margin: 0;
  }
  .facts dd {
    margin: 0;
    font-variant-numeric: tabular-nums;
  }
  .warnings {
    margin: 0;
    padding-left: 1.25rem;
  }
  .list {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .rows li {
    display: flex;
    gap: 0.5rem;
    align-items: center;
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
  .tag {
    font-size: 0.8em;
    padding: 0 0.3rem;
    border: 1px solid var(--border);
    border-radius: var(--radius);
  }
  .notice {
    margin: 0;
    padding: 0.4rem 0.6rem;
    border-left: 4px solid var(--accent);
    background: var(--surface);
  }
  .muted {
    opacity: 0.8;
  }
  .strong {
    font-weight: 600;
  }
  .check,
  .typed {
    display: flex;
    gap: 0.5rem;
    align-items: center;
    flex-wrap: wrap;
  }
  .danger {
    color: var(--danger, #b3261e);
  }
  .buttons {
    display: flex;
    justify-content: flex-end;
    gap: 0.5rem;
    margin-top: 0.5rem;
  }
  progress {
    width: 100%;
  }
</style>
