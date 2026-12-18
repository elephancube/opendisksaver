<script lang="ts">
  import { itemMenu } from '../lib/itemMenu';
  import { untrack } from 'svelte';
  import {
    api,
    type ExecProgress,
    type ExecutionSummary,
    type FollowUpFilter,
    type FollowUpProgress,
    type FollowUpRow,
    type OnlineOnlyRow,
    type UnpinPreviewHandle,
  } from '../lib/api';
  import { fmt, t, type MessageKey } from '../lib/i18n/index.svelte';
  import {
    canExecuteOnline,
    followUpHeadline,
    followUpStatusMessage,
    freedSoFar,
    onlineBlocked,
    onlineWarnings,
  } from '../lib/online';
  import { codeMessage, PAGE_SIZE, volumeName, warningMessage } from '../lib/preview';
  import { results } from '../lib/stores/results.svelte';
  import { view } from '../lib/stores/view.svelte';
  import ErrorBanner from './ErrorBanner.svelte';
  import ExcludedList from './ExcludedList.svelte';
  import ResultItems from './ResultItems.svelte';

  /**
   * Preview → confirm → execute → follow-up screen of "make online-only" (spec 9.2, 9.3,
   * 10.1). `nodes` are the picked nodes (a sync folder or files in it). The backend decides
   * what is eligible and re-checks every file right before acting; this view only shows it.
   */
  let {
    nodes,
    minAgeDays = null,
    initialAllowPinned = false,
    onclose,
  }: {
    nodes: number[];
    /** Only files not used for at least this many days (the proposal's age selection). */
    minAgeDays?: number | null;
    /** Start with the pinned opt-in checked (explicit "Unpin to free N more"). */
    initialAllowPinned?: boolean;
    onclose: () => void;
  } = $props();

  type Phase = 'loading' | 'preview' | 'running' | 'done';
  let phase = $state<Phase>('loading');
  let handle = $state.raw<UnpinPreviewHandle | null>(null);
  let error = $state<unknown>(null);
  /** Per-operation opt-in: never persisted, off for every new preview. */
  let allowPinned = $state(untrack(() => initialAllowPinned));
  let typed = $state('');
  let progress = $state.raw<ExecProgress | null>(null);
  let outcome = $state.raw<ExecutionSummary | null>(null);
  let follow = $state.raw<FollowUpProgress | null>(null);
  let following = $state(false);
  let cancelling = $state(false);
  let showExcluded = $state(false);
  let showFiles = $state(false);
  let showResultItems = $state(false);
  let files = $state.raw<OnlineOnlyRow[]>([]);
  let filesTotal = $state(0);
  let followFilter = $state<FollowUpFilter>('pending');
  let followRows = $state.raw<FollowUpRow[]>([]);
  let followTotal = $state(0);

  const summary = $derived(handle?.summary ?? null);
  const ready = $derived(summary !== null && canExecuteOnline(summary, typed));
  const warnings = $derived(summary ? onlineWarnings(summary) : []);
  const freed = $derived(follow ? freedSoFar(follow) : null);

  $effect(() => {
    const scanId = results.scanId;
    const pinned = allowPinned;
    if (scanId === null) return;
    let stale = false;
    phase = 'loading';
    files = [];
    showFiles = false;
    showExcluded = false;
    // Only the scan and the pinned opt-in recompute the preview; the picks are read untracked.
    untrack(() => api.unpinPreview(scanId, { nodes, rules: [] }, pinned, minAgeDays)).then(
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

  async function loadFiles(reset: boolean) {
    if (!handle) return;
    try {
      const page = await api.unpinPreviewItems(
        handle.previewId,
        reset ? 0 : files.length,
        PAGE_SIZE,
      );
      files = reset ? page.items : [...files, ...page.items];
      filesTotal = page.total;
    } catch (e) {
      error = e;
    }
  }

  async function loadFollowRows(reset: boolean) {
    if (!handle) return;
    try {
      const page = await api.unpinFollowUpItems(
        handle.previewId,
        followFilter,
        reset ? 0 : followRows.length,
        PAGE_SIZE,
      );
      followRows = reset ? page.items : [...followRows, ...page.items];
      followTotal = page.total;
    } catch (e) {
      error = e;
    }
  }

  async function run() {
    if (!handle || !summary || !ready) return;
    error = null;
    phase = 'running';
    try {
      await api.unpinExecute(
        handle.previewId,
        summary.bulk === null ? null : typed.trim(),
        (event) => {
          if (event.kind === 'progress') progress = event.progress;
          else if (event.kind === 'finished') {
            outcome = event.summary;
            following = event.followed;
            phase = 'done';
          } else if (event.kind === 'followUp') {
            follow = event.progress;
            if (event.progress.finished) following = false;
            if (followRows.length > 0) void loadFollowRows(true);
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
    await api.unpinCancel();
  }

  async function stopFollowUp() {
    if (handle) await api.unpinFollowUpCancel(handle.previewId);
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
  <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="online-title">
    <h2 id="online-title">
      {phase === 'done' ? t('online.result.heading') : t('online.heading')}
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
      <p class="muted">{t('online.intro')}</p>
      {#if minAgeDays !== null}
        <p class="muted">{t('online.minAge', { days: fmt.number(minAgeDays) })}</p>
      {/if}

      <div class="hero">
        <span class="hero-label">{t('online.expected')}</span>
        <span class="hero-number">{fmt.bytes(summary.expectedFreed)}</span>
        <span class="muted">{t('online.expectedHint')}</span>
      </div>
      <dl class="facts">
        <dt>{t('actions.files')}</dt>
        <dd>{fmt.number(summary.files)}</dd>
        <dt>{t('actions.logicalSize')}</dt>
        <dd>{fmt.bytes(summary.logical)}</dd>
        <dt>{t('actions.allocatedSize')}</dt>
        <dd>{fmt.bytes(summary.allocated)}</dd>
      </dl>

      {#if summary.roots.length > 0}
        <section>
          <h3>{t('online.roots.heading')}</h3>
          <ul class="plain">
            {#each summary.roots as r (r.path)}
              <li>
                <strong title={r.path}>{r.name}</strong>:
                {t('online.roots.row', {
                  count: fmt.number(r.tally.files),
                  size: fmt.bytes(r.tally.allocated),
                })}
                {#if r.pinned.files > 0}
                  <span class="bad">
                    {t('online.roots.pinned', {
                      count: fmt.number(r.pinned.files),
                      size: fmt.bytes(r.pinned.allocated),
                    })}
                  </span>
                {/if}
              </li>
            {/each}
          </ul>
        </section>
      {/if}

      {#if summary.pinnedAvailable.files > 0 || allowPinned}
        <section class="pinned">
          <h3>{t('online.pinned.title')}</h3>
          <label class="check">
            <input type="checkbox" bind:checked={allowPinned} />
            <span>
              {t('online.pinned.consent', {
                count: fmt.number(
                  allowPinned ? summary.pinnedIncluded.files : summary.pinnedAvailable.files,
                ),
                size: fmt.bytes(
                  allowPinned
                    ? summary.pinnedIncluded.allocated
                    : summary.pinnedAvailable.allocated,
                ),
              })}
            </span>
          </label>
          <p class="muted">{t('online.pinned.hint')}</p>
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

      {#if summary.leftBelow.length > 0}
        <section>
          <h3>{t('online.leftBelow')}</h3>
          <ul class="plain">
            {#each summary.leftBelow as x (x.reason)}
              {@const m = codeMessage('actions.exclude', x.reason)}
              <li>{t(m.key, m.params)}: {fmt.number(x.items)}</li>
            {/each}
          </ul>
        </section>
      {/if}

      {#if summary.excluded > 0}
        <section>
          <h3>{t('actions.excluded', { count: fmt.number(summary.excluded) })}</h3>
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
            <ExcludedList previewId={handle.previewId} kind="unpin" />
          {/if}
        </section>
      {/if}

      {#if summary.files > 0}
        <section>
          <h3>{t('online.files', { count: fmt.number(summary.files) })}</h3>
          <button
            type="button"
            class="link"
            aria-expanded={showFiles}
            onclick={() => {
              showFiles = !showFiles;
              if (showFiles) void loadFiles(true);
            }}
          >
            {showFiles ? t('actions.hide') : t('actions.show')}
          </button>
          {#if showFiles}
            <ul class="rows">
              {#each files as f (f.node)}
                <li use:itemMenu={{ scanId: results.scanId, node: f.node }}>
                  <span class="path" title={f.path}>{f.path}</span>
                  {#if f.pinned}<span class="bad">{t('online.pinnedFile')}</span>{/if}
                  <span class="num">{fmt.bytes(f.allocated)}</span>
                </li>
              {/each}
            </ul>
            {#if files.length < filesTotal}
              <button type="button" onclick={() => void loadFiles(false)}>
                {t('actions.showMore', { count: fmt.number(filesTotal - files.length) })}
              </button>
            {/if}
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
          <label class="check">
            <span>{t('actions.bulk.label')}</span>
            <input
              type="text"
              inputmode="numeric"
              bind:value={typed}
              autocomplete="off"
              spellcheck="false"
            />
          </label>
          <p class="muted">{t('actions.bulk.expected', { expected: summary.bulk.expected })}</p>
        </section>
      {/if}

      {#if onlineBlocked(summary)}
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
          {summary.dryRun ? t('online.executeDry') : t('online.execute')}
        </button>
      </div>
    {:else if phase === 'running'}
      <section>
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
        {/if}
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
        <p>
          {outcome.dryRun
            ? t('online.result.simulated', { count: fmt.number(outcome.simulated.items) })
            : t('online.result.unpinned', {
                count: fmt.number(outcome.succeeded.items),
                size: fmt.bytes(outcome.succeeded.freed),
              })}
        </p>
        {#if outcome.skipped.items + outcome.failed.items + outcome.notRun.items > 0}
          <p class="muted">
            {t('online.result.notDone', {
              skipped: fmt.number(outcome.skipped.items),
              failed: fmt.number(outcome.failed.items),
              notRun: fmt.number(outcome.notRun.items),
            })}
          </p>
        {/if}
        {#if outcome.skippedByReason.length > 0}
          <ul class="plain">
            {#each outcome.skippedByReason as s (s.reason)}
              {@const m = codeMessage('actions.skip', s.reason)}
              <li>{t(m.key, m.params)}: {fmt.number(s.items)}</li>
            {/each}
          </ul>
        {/if}
        {#if !outcome.journalComplete}
          <p class="notice warn">{t('actions.result.journalIncomplete')}</p>
        {/if}

        {#if following || follow}
          <section class="follow" aria-live="polite">
            <h3>{t('online.followUp.heading')}</h3>
            <p class="strong">
              {follow ? t(followUpHeadline(follow)) : t('online.followUp.running')}
            </p>
            {#if follow}
              <ul class="plain">
                <li>
                  {t('online.followUp.freed', {
                    count: fmt.number(follow.freed.items),
                    size: fmt.bytes(follow.freed.allocated),
                  })}
                </li>
                <li>
                  {t('online.followUp.pending', {
                    count: fmt.number(follow.pending.items),
                    size: fmt.bytes(follow.pending.allocated),
                  })}
                </li>
                {#if follow.failed.items > 0}
                  <li class="bad">
                    {t('online.followUp.failed', {
                      count: fmt.number(follow.failed.items),
                      size: fmt.bytes(follow.failed.allocated),
                    })}
                  </li>
                {/if}
              </ul>
              {#if follow.awaitingProvider > 0}
                <p class="muted">{t('online.followUp.openFiles')}</p>
              {/if}
              {#if follow.notInSync > 0}
                <p class="muted">
                  {t('online.followUp.notInSync', { count: fmt.number(follow.notInSync) })}
                </p>
              {/if}
              {#if follow.providerSchedule > 0}
                <p class="muted">
                  {t('online.followUp.providerSchedule', {
                    count: fmt.number(follow.providerSchedule),
                  })}
                </p>
              {/if}
              {#if freed !== null}
                <p>
                  {t('online.followUp.space', {
                    volume: volumeName('', outcome.space[0]?.mountPath),
                    size: fmt.bytes(Math.max(0, freed)),
                  })}
                </p>
              {/if}
              <div class="filters" role="group" aria-label={t('actions.filter.label')}>
                {#each ['pending', 'freed', 'failed', 'all'] as const as f (f)}
                  <button
                    type="button"
                    class:active={followFilter === f && followRows.length > 0}
                    onclick={() => {
                      followFilter = f;
                      void loadFollowRows(true);
                    }}
                  >
                    {t(`online.followUp.filter.${f}`)}
                  </button>
                {/each}
              </div>
              {#if followRows.length > 0}
                <ul class="rows">
                  {#each followRows as r (r.index)}
                    {@const m = followUpStatusMessage(r.status)}
                    <li use:itemMenu={{ scanId: results.scanId, node: r.node }}>
                      <span class="path" title={r.path}>{r.path}</span>
                      <span class="muted">{t(m.key, m.params)}</span>
                      <span class="num">{fmt.bytes(r.allocated)}</span>
                    </li>
                  {/each}
                </ul>
                {#if followRows.length < followTotal}
                  <button type="button" onclick={() => void loadFollowRows(false)}>
                    {t('actions.showMore', {
                      count: fmt.number(followTotal - followRows.length),
                    })}
                  </button>
                {/if}
              {/if}
            {:else}
              <p class="muted">{t('online.followUp.waiting')}</p>
            {/if}
            {#if following}
              <button type="button" onclick={() => void stopFollowUp()}>
                {t('online.followUp.stop')}
              </button>
            {/if}
          </section>
        {/if}

        {#if handle}
          <button
            type="button"
            class="link"
            aria-expanded={showResultItems}
            onclick={() => (showResultItems = !showResultItems)}
          >
            {showResultItems ? t('actions.result.hideItems') : t('actions.result.showItems')}
          </button>
          {#if showResultItems}
            <ResultItems previewId={handle.previewId} kind="unpin" />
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
    width: min(56rem, 96vw);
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
    border-left: 4px solid #3b82f6;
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
    margin: 0;
  }
  .facts dd {
    margin: 0;
    font-variant-numeric: tabular-nums;
  }
  .pinned {
    padding: 0.6rem 0.75rem;
    border: 1px solid var(--border);
    border-left: 4px solid #d97706;
    border-radius: var(--radius);
    background: var(--surface);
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
  .follow {
    padding: 0.6rem 0.75rem;
    border: 1px solid var(--border);
    border-left: 4px solid #3b82f6;
    border-radius: var(--radius);
    background: var(--surface);
  }
  .check {
    display: flex;
    gap: 0.5rem;
    align-items: center;
    flex-wrap: wrap;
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
  .rows {
    margin: 0;
    padding: 0;
    list-style: none;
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
  .num {
    font-variant-numeric: tabular-nums;
  }
  .bad {
    color: var(--danger-fg);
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
  .filters {
    display: flex;
    gap: 0.4rem;
    flex-wrap: wrap;
  }
  .filters .active {
    background: var(--accent);
    color: var(--accent-fg);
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
