<script lang="ts">
  import { itemMenu } from '../lib/itemMenu';
  import FolderLink from './FolderLink.svelte';
  import { api, type CloudCaches, type RuleGroup, type VerdictSummary } from '../lib/api';
  import type { SizeTally } from '../lib/bindings/SizeTally';
  import type { KeepBreakdown } from '../lib/bindings/KeepBreakdown';
  import { fmt, t, type MessageKey } from '../lib/i18n/index.svelte';
  import { groupsOf } from '../lib/preview';
  import { duplicates } from '../lib/stores/duplicates.svelte';
  import { results } from '../lib/stores/results.svelte';
  import { view } from '../lib/stores/view.svelte';
  import ErrorBanner from './ErrorBanner.svelte';
  import OnlineOnlyPreview from './OnlineOnlyPreview.svelte';
  import OnlineProposal from './OnlineProposal.svelte';
  import type { OnlineLaunch } from '../lib/online';
  import RuleGroupList from './RuleGroupList.svelte';

  /** Opens the duplicates screen and searches right away; an existing result is kept. */
  function findDuplicates() {
    if (results.scanId !== null) duplicates.ensureStarted(results.scanId);
    view.show('duplicates');
  }

  /**
   * Results summary (spec 12, item 2): the big "safe to delete" number, then the categories in
   * a fixed order (online-only, safe to delete, duplicates, review), skipped counts and sync
   * folders. `Unclassified` is shown only in the folder tree.
   */
  const KEEP_KINDS: (keyof KeepBreakdown)[] = [
    'denied',
    'unregisteredSyncFolder',
    'syncFolder',
    'cloudPinned',
    'cloudExcluded',
    'cloudNotInSync',
    'cloudUnknown',
    'cloudOnlineOnly',
    'cloudProviderNotSupported',
    'cloudPlaceholder',
    'notIndividuallyScanned',
  ];

  let summary = $state.raw<VerdictSummary | null>(null);
  let groups = $state.raw<RuleGroup[]>([]);
  let error = $state<unknown>(null);
  let open = $state({ onlineOnly: false, safeToDelete: true, review: false });
  let caches = $state.raw<CloudCaches | null>(null);
  /** The selection whose "make online-only" preview is open. */
  let launch = $state.raw<OnlineLaunch | null>(null);

  // Cloud caches outside sync folders (Google Drive streaming): information only, once.
  $effect(() => {
    let stale = false;
    api.getCloudCaches().then(
      (c) => {
        if (!stale) caches = c;
      },
      () => {},
    );
    return () => {
      stale = true;
    };
  });

  $effect(() => {
    const scanId = results.scanId;
    summary = null;
    groups = [];
    error = null;
    if (scanId === null) return;
    let stale = false;
    Promise.all([api.getVerdictSummary(scanId), api.getRuleGroups(scanId)]).then(
      ([s, g]) => {
        if (stale) return;
        summary = s;
        groups = g;
      },
      (e: unknown) => {
        if (!stale) error = e;
      },
    );
    return () => {
      stale = true;
    };
  });

  function size(tally: SizeTally): number {
    return results.sizeMode === 'logical' ? tally.logical : tally.allocated;
  }

  function totalOf(verdict: string): SizeTally | undefined {
    return summary?.totals.find((x) => x.verdict === verdict)?.tally;
  }

  const safe = $derived(totalOf('safeToDelete'));
  const review = $derived(totalOf('review'));
  const safeGroups = $derived(groupsOf(groups, 'safeToDelete'));
  const reviewGroups = $derived(groupsOf(groups, 'review'));
</script>

{#if launch !== null}
  <OnlineOnlyPreview
    nodes={launch.nodes}
    minAgeDays={launch.minAgeDays}
    initialAllowPinned={launch.allowPinned}
    onclose={() => (launch = null)}
  />
{/if}

<section class="summary" aria-label={t('summary.heading')}>
  {#if error}
    <ErrorBanner {error} ondismiss={() => (error = null)} />
  {/if}
  {#if summary === null}
    {#if !error}<p class="muted">{t('verdicts.loading')}</p>{/if}
  {:else}
    {#if summary.folderOnly}
      <p class="muted">{t('verdicts.folderOnly')}</p>
    {/if}
    {#if summary.discoveryWarnings.length > 0}
      <p class="warning" role="status">{t('verdicts.warnings')}</p>
    {/if}

    <OnlineProposal {summary} {caches} onlaunch={(l) => (launch = l)} />

    <div class="hero">
      <span class="hero-label">{t('summary.hero.label')}</span>
      {#if safe && safe.files > 0}
        <span class="hero-number">{fmt.bytes(safe.allocated)}</span>
        <span class="muted">{t('summary.hero.note')}</span>
      {:else}
        <span class="muted">{t('summary.hero.none')}</span>
      {/if}
    </div>

    <!-- 2. Safe to delete -->
    <section class="cat v-safeToDelete" aria-labelledby="cat-safe">
      <header>
        <h3 id="cat-safe">{t('summary.safe.title')}</h3>
        <span class="amount">{safe ? fmt.bytes(size(safe)) : ''}</span>
        <span class="muted">{safe ? t('verdicts.fileCount', { count: safe.files }) : ''}</span>
      </header>
      <p class="body">{t('summary.safe.body')}</p>
      <button
        type="button"
        class="toggle"
        aria-expanded={open.safeToDelete}
        onclick={() => (open.safeToDelete = !open.safeToDelete)}
      >
        <span aria-hidden="true">{open.safeToDelete ? '▾' : '▸'}</span>
        {open.safeToDelete ? t('summary.collapse') : t('summary.expand')}
        ({t('summary.rulesCount', { count: safeGroups.length })})
      </button>
      {#if open.safeToDelete}
        {#if safeGroups.length === 0}
          <p class="muted">{t('summary.noRules')}</p>
        {:else}
          <RuleGroupList groups={safeGroups} onerror={(e) => (error = e)} />
        {/if}
      {/if}
    </section>

    <!-- 3. Duplicates: placeholder -->
    <section class="cat v-duplicates" aria-labelledby="cat-dupes">
      <header>
        <h3 id="cat-dupes">{t('summary.dupes.title')}</h3>
      </header>
      <p class="body">{t('summary.dupes.body')}</p>
      <button type="button" class="toggle" onclick={findDuplicates}>
        {t('summary.dupes.open')}
      </button>
    </section>

    <!-- 4. Review -->
    <section class="cat v-review" aria-labelledby="cat-review">
      <header>
        <h3 id="cat-review">{t('summary.review.title')}</h3>
        <span class="amount">{review ? fmt.bytes(size(review)) : ''}</span>
        <span class="muted">{review ? t('verdicts.fileCount', { count: review.files }) : ''}</span>
      </header>
      <p class="body">{t('summary.review.body')}</p>
      {#if summary.reviewCondition.files > 0}
        <p class="muted">
          {t('verdicts.reviewCondition', { size: fmt.bytes(size(summary.reviewCondition)) })}
        </p>
      {/if}
      <button
        type="button"
        class="toggle"
        aria-expanded={open.review}
        onclick={() => (open.review = !open.review)}
      >
        <span aria-hidden="true">{open.review ? '▾' : '▸'}</span>
        {open.review ? t('summary.collapse') : t('summary.expand')}
        ({t('summary.rulesCount', { count: reviewGroups.length })})
      </button>
      {#if open.review}
        {#if reviewGroups.length === 0}
          <p class="muted">{t('summary.noRules')}</p>
        {:else}
          <RuleGroupList groups={reviewGroups} onerror={(e) => (error = e)} />
        {/if}
      {/if}
    </section>

    {#if summary.disabledRules > 0}
      <p class="muted">{t('verdicts.disabledRules', { count: summary.disabledRules })}</p>
    {/if}

    <section class="cat v-keep" aria-labelledby="cat-skipped">
      <header><h3 id="cat-skipped">{t('summary.skipped.heading')}</h3></header>
      <p class="muted">
        {results.summary && results.summary.skipped > 0
          ? t('summary.skipped.scan', { count: fmt.number(results.summary.skipped) })
          : t('summary.skipped.none')}
      </p>
      <p class="strong">{t('verdicts.keep.heading')}</p>
      <dl>
        {#each KEEP_KINDS as kind (kind)}
          {@const tally = summary.keep[kind]}
          {#if tally.files > 0}
            <dt>{t(`verdicts.keep.${kind}` as MessageKey)}</dt>
            <dd>{fmt.bytes(size(tally))} · {t('verdicts.fileCount', { count: tally.files })}</dd>
          {/if}
        {/each}
      </dl>

      {#if summary.syncRoots.length > 0}
        <p class="strong">{t('verdicts.syncRoots.heading')}</p>
        <p class="muted">{t('summary.sync.note')}</p>
        <ul class="sync">
          {#each summary.syncRoots as root (root.path + root.provider)}
            <li use:itemMenu={{ scanId: results.scanId, node: root.node }}>
              <span class="strong">{root.name}</span>
              <span class="path"><FolderLink node={root.node} path={root.path} /></span>
              <span class="muted">
                {root.registered
                  ? t('verdicts.syncRoots.registered')
                  : t('verdicts.syncRoots.unregistered')}
              </span>
              {#if root.advice !== 'onlineOnlyHere'}
                <span class="muted">{t(`verdicts.syncRoots.advice.${root.advice}`)}</span>
              {/if}
              {#if root.foundInScan}
                <span class="num">{fmt.bytes(size(root.tally))}</span>
              {:else}
                <span class="muted">{t('verdicts.syncRoots.notInScan')}</span>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </section>
  {/if}
</section>

<style>
  .summary {
    display: flex;
    flex-direction: column;
    gap: 0.6rem;
    padding: 0.5rem;
  }
  .hero {
    display: flex;
    flex-direction: column;
    gap: 0.15rem;
    padding: 0.6rem 0.9rem;
    background: var(--surface);
    border: 1px solid var(--border);
    border-left: 4px solid #16a34a;
    border-radius: var(--radius);
  }
  .hero-label {
    font-weight: 600;
  }
  .hero-number {
    font-size: 2.2rem;
    font-weight: 700;
    line-height: 1.1;
    font-variant-numeric: tabular-nums;
  }
  .cat {
    padding: 0.5rem 0.75rem;
    background: var(--surface);
    border: 1px solid var(--border);
    border-left: 4px solid var(--verdict-color, var(--border));
    border-radius: var(--radius);
  }
  .cat header {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 0.25rem 0.75rem;
  }
  h3 {
    margin: 0;
    font-size: 1rem;
  }
  .amount {
    font-size: 1.15rem;
    font-weight: 600;
    font-variant-numeric: tabular-nums;
  }
  .body {
    margin: 0.25rem 0;
  }
  .toggle {
    padding: 0.1rem 0;
    border: 0;
    background: none;
    color: var(--accent);
    font: inherit;
    cursor: pointer;
  }
  .muted {
    margin: 0.15rem 0;
    opacity: 0.75;
    font-size: 0.85rem;
  }
  .strong {
    font-weight: 600;
    margin: 0.4rem 0 0;
  }
  .warning {
    margin: 0;
    padding: 0.4rem 0.6rem;
    border: 1px solid var(--border);
    border-left: 4px solid var(--accent);
    border-radius: var(--radius);
  }
  dl {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 0.2rem 1rem;
    margin: 0.3rem 0 0;
  }
  dd {
    margin: 0;
    font-variant-numeric: tabular-nums;
  }
  .sync {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .sync li {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 0.3rem 0.75rem;
    padding: 0.25rem 0;
    border-bottom: 1px solid var(--border);
  }
  .num {
    font-variant-numeric: tabular-nums;
  }
  .path {
    max-width: 40rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .v-safeToDelete {
    --verdict-color: #16a34a;
  }
  .v-duplicates {
    --verdict-color: #8b5cf6;
  }
  .v-review {
    --verdict-color: #d97706;
  }
  .v-keep {
    --verdict-color: #6b7280;
  }
</style>
