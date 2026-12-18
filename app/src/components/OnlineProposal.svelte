<script lang="ts">
  import { itemMenu } from '../lib/itemMenu';
  import FolderLink from './FolderLink.svelte';
  import type { CloudCaches, SyncRootSummary, VerdictSummary } from '../lib/api';
  import { fmt, t } from '../lib/i18n/index.svelte';
  import {
    AGE_DAYS_QUARTER,
    ageChoices,
    canActOnRoot,
    canLaunchPinned,
    canLaunchRoot,
    groupRoots,
    launchRoot,
    totalFreeable,
    type OnlineLaunch,
  } from '../lib/online';
  import { results } from '../lib/stores/results.svelte';

  /**
   * "Space you can free without deleting" (spec 9.2), shown before the deletion suggestions:
   * per sync folder what could be made online-only, one-click selections by last use, the
   * pinned files as a separate box, and information for folders this app does not touch
   * (9.4, 9.5). It only chooses a selection; the preview opens through `onlaunch` and the
   * backend decides and re-checks everything.
   */
  let {
    summary,
    caches,
    onlaunch,
  }: {
    summary: VerdictSummary;
    caches: CloudCaches | null;
    onlaunch: (launch: OnlineLaunch) => void;
  } = $props();

  const groups = $derived(groupRoots(summary.syncRoots));
  const total = $derived(totalFreeable(groups.offered));
  const visible = $derived(
    groups.offered.length + groups.infoOnly.length + groups.untouched.length > 0 ||
      (caches?.caches.length ?? 0) > 0,
  );

  function open(root: SyncRootSummary, opts: { minAgeDays?: number; allowPinned?: boolean }) {
    const l = launchRoot(root, opts);
    if (l) onlaunch(l);
  }

  function ageLabel(days: number): 'year' | 'quarter' {
    return days === AGE_DAYS_QUARTER ? 'quarter' : 'year';
  }
</script>

{#if visible}
  <section class="proposal" aria-labelledby="proposal-title">
    <header>
      <h3 id="proposal-title">{t('proposal.title')}</h3>
      {#if total > 0}<span class="amount">{fmt.bytes(total)}</span>{/if}
    </header>
    <p class="body">{t('proposal.body')}</p>

    {#each groups.offered as root (root.path + root.provider)}
      {@const choices = ageChoices(root)}
      <div class="root" use:itemMenu={{ scanId: results.scanId, node: root.node }}>
        <p class="line">
          <span class="strong">{root.name}</span>
          <span class="path"><FolderLink node={root.node} path={root.path} parens /></span>
          {#if root.cloud.candidates.files > 0}
            <span class="num">
              {t('proposal.root.freeable', { size: fmt.bytes(root.cloud.candidates.allocated) })}
            </span>
          {:else}
            <span class="muted">{t('proposal.root.none')}</span>
          {/if}
        </p>
        {#each choices as c (c.days)}
          <p class="line sub">
            <span>
              {t(`proposal.age.${ageLabel(c.days)}`, { size: fmt.bytes(c.tally.allocated) })}
            </span>
            {#if canActOnRoot(root)}
              <button
                type="button"
                class="act"
                disabled={root.node === null}
                onclick={() => open(root, { minAgeDays: c.days })}
              >
                {t('proposal.age.free', { size: fmt.bytes(c.tally.allocated) })}
              </button>
            {/if}
          </p>
        {/each}
        {#if !canActOnRoot(root)}
          <p class="advice">{t(`verdicts.syncRoots.advice.${root.advice}`)}</p>
        {/if}
        {#if canLaunchRoot(root)}
          <p class="line sub">
            <button type="button" class="act" onclick={() => open(root, {})}>
              {t('proposal.free.all', { size: fmt.bytes(root.cloud.candidates.allocated) })}
            </button>
          </p>
        {/if}
        {#if canLaunchPinned(root)}
          <div class="pinned">
            <p class="strong">{t('proposal.pinned.title')}</p>
            <p class="muted">
              {t('proposal.pinned.body', {
                count: fmt.number(root.cloud.pinned.files),
                size: fmt.bytes(root.cloud.pinned.allocated),
              })}
            </p>
            <button type="button" class="act" onclick={() => open(root, { allowPinned: true })}>
              {t('proposal.pinned.unpin', { size: fmt.bytes(root.cloud.pinned.allocated) })}
            </button>
          </div>
        {/if}
        {#if root.cloud.onlineOnly.files > 0}
          <p class="muted">
            {t('summary.online.alreadyOnline', { count: fmt.number(root.cloud.onlineOnly.files) })}
          </p>
        {/if}
      </div>
    {/each}

    {#each groups.infoOnly as root (root.path + root.provider)}
      <div class="root" use:itemMenu={{ scanId: results.scanId, node: root.node }}>
        <p class="line">
          <span class="strong">{root.name}</span>
          <span class="path"><FolderLink node={root.node} path={root.path} parens /></span>
          <span class="num">{fmt.bytes(root.tally.allocated)}</span>
        </p>
        <p class="muted">{t(`verdicts.syncRoots.advice.${root.advice}`)}</p>
      </div>
    {/each}

    {#each groups.untouched as root (root.path + root.provider)}
      <div class="root" use:itemMenu={{ scanId: results.scanId, node: root.node }}>
        <p class="line">
          <span class="strong">{root.name}</span>
          <span class="path"><FolderLink node={root.node} path={root.path} parens /></span>
          <span class="muted">{t('verdicts.syncRoots.unregistered')}</span>
          <span class="num">
            {fmt.bytes(results.sizeMode === 'logical' ? root.tally.logical : root.tally.allocated)}
          </span>
        </p>
        <p class="muted">{t(`verdicts.syncRoots.advice.${root.advice}`)}</p>
      </div>
    {/each}

    {#each caches?.caches ?? [] as cache, i (i)}
      {#if cache.bytes !== null}
        <p class="muted">{t('summary.cache.googleDrive', { size: fmt.bytes(cache.bytes) })}</p>
      {/if}
      {#if cache.virtualDrives.length > 0}
        <p class="muted">
          {t('summary.cache.virtualDrive', { drives: cache.virtualDrives.join(', ') })}
        </p>
      {/if}
    {/each}
  </section>
{/if}

<style>
  .proposal {
    padding: 0.5rem 0.75rem;
    background: var(--surface);
    border: 1px solid var(--border);
    border-left: 4px solid #3b82f6;
    border-radius: var(--radius);
  }
  header {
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
    font-size: 1.4rem;
    font-weight: 700;
    font-variant-numeric: tabular-nums;
  }
  .body {
    margin: 0.25rem 0;
  }
  .root {
    padding: 0.35rem 0;
    border-top: 1px solid var(--border);
  }
  .line {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 0.3rem 0.75rem;
    margin: 0.15rem 0;
  }
  .sub {
    padding-left: 1rem;
  }
  .pinned {
    margin: 0.4rem 0 0.2rem 1rem;
    padding: 0.35rem 0.6rem;
    border: 1px dashed var(--border);
    border-radius: var(--radius);
  }
  .pinned p {
    margin: 0.1rem 0;
  }
  .strong {
    font-weight: 600;
  }
  .muted {
    margin: 0.15rem 0;
    opacity: 0.75;
    font-size: 0.85rem;
  }
  .num {
    font-variant-numeric: tabular-nums;
  }
  .path {
    max-width: 30rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .act {
    font-size: 0.85rem;
  }
  .advice {
    margin: 0.25rem 0 0.15rem 1rem;
    font-size: 0.85rem;
  }
</style>
