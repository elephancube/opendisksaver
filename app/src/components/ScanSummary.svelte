<script lang="ts">
  import type { ScanSummary } from '../lib/bindings/ScanSummary';
  import { formatElapsed } from '../lib/scan';
  import { fmt, t, type MessageKey } from '../lib/i18n/index.svelte';

  export type SkipReasonKey =
    'accessDenied' | 'sharingViolation' | 'notFound' | 'pathTooLong' | 'other';

  /** Optional extras the backend may report beyond the base summary. */
  export interface SummaryExtras {
    skippedByReason?: Partial<Record<SkipReasonKey, number>>;
    notFollowedLinks?: number;
    cloudUnexpanded?: number;
  }

  let { summary, extras = {} }: { summary: ScanSummary; extras?: SummaryExtras } = $props();

  const reasons = $derived(
    Object.entries(extras.skippedByReason ?? {}).filter(([, n]) => (n ?? 0) > 0) as [
      SkipReasonKey,
      number,
    ][],
  );
</script>

<section class="summary">
  <h3>{t('scan.summary.heading')}</h3>
  <dl>
    <dt>{t('scan.summary.method')}</dt>
    <dd>{t(`header.method.${summary.method}` as MessageKey)}</dd>
    <dt>{t('scan.summary.privilege')}</dt>
    <dd>{t(summary.elevated ? 'header.privilege.admin' : 'header.privilege.standard')}</dd>
    <dt>{t('scan.summary.duration')}</dt>
    <dd>{formatElapsed(summary.durationMs)}</dd>
    <dt>{t('scan.summary.files')}</dt>
    <dd>{fmt.number(summary.totals.files)}</dd>
    <dt>{t('scan.summary.folders')}</dt>
    <dd>{fmt.number(summary.totals.dirs)}</dd>
    <dt>{t('scan.summary.logical')}</dt>
    <dd>{fmt.bytes(summary.totals.bytesLogical)}</dd>
    <dt>{t('scan.summary.allocated')}</dt>
    <dd>{fmt.bytes(summary.totals.bytesAllocated)}</dd>
    <dt>{t('scan.summary.skipped')}</dt>
    <dd>{fmt.number(summary.skipped)}</dd>
    {#if extras.notFollowedLinks !== undefined}
      <dt>{t('scan.summary.notFollowed')}</dt>
      <dd>{fmt.number(extras.notFollowedLinks)}</dd>
    {/if}
    {#if extras.cloudUnexpanded !== undefined}
      <dt>{t('scan.summary.cloudUnexpanded')}</dt>
      <dd>{fmt.number(extras.cloudUnexpanded)}</dd>
    {/if}
  </dl>
  {#if reasons.length > 0}
    <h4>{t('scan.summary.skippedReasons')}</h4>
    <ul>
      {#each reasons as [reason, count] (reason)}
        <li>{t(`scan.skip.${reason}` as MessageKey)}: {fmt.number(count)}</li>
      {/each}
    </ul>
  {/if}
</section>

<style>
  .summary {
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 1rem;
  }
  h3,
  h4 {
    margin: 0 0 0.5rem;
  }
  dl {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 0.3rem 1.5rem;
    margin: 0 0 0.75rem;
  }
  dt {
    opacity: 0.75;
  }
  dd {
    margin: 0;
    font-variant-numeric: tabular-nums;
  }
  ul {
    margin: 0;
    padding-left: 1.2rem;
  }
</style>
