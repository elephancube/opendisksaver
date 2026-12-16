<script lang="ts">
  import type { ProgressSnapshot } from '../lib/bindings/ProgressSnapshot';
  import { formatElapsed } from '../lib/scan';
  import { fmt, t } from '../lib/i18n/index.svelte';

  let {
    label,
    snapshot,
    elapsedMs,
    cancelling = false,
    oncancel,
  }: {
    label: string;
    snapshot: ProgressSnapshot;
    elapsedMs: number;
    cancelling?: boolean;
    oncancel: () => void;
  } = $props();
</script>

<div class="panel" aria-live="polite">
  <h3>{t('scan.progress.heading', { label })}</h3>
  <dl>
    <dt>{t('scan.progress.files')}</dt>
    <dd>{fmt.number(snapshot.files)}</dd>
    <dt>{t('scan.progress.folders')}</dt>
    <dd>{fmt.number(snapshot.dirs)}</dd>
    <dt>{t('scan.progress.logical')}</dt>
    <dd>{fmt.bytes(snapshot.bytesLogical)}</dd>
    <dt>{t('scan.progress.allocated')}</dt>
    <dd>{fmt.bytes(snapshot.bytesAllocated)}</dd>
    <dt>{t('scan.progress.skipped')}</dt>
    <dd>{fmt.number(snapshot.skipped)}</dd>
    <dt>{t('scan.progress.elapsed')}</dt>
    <dd>{formatElapsed(elapsedMs)}</dd>
  </dl>
  <button type="button" disabled={cancelling} onclick={oncancel}>
    {cancelling ? t('scan.cancelling') : t('scan.cancel')}
  </button>
</div>

<style>
  .panel {
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 1rem;
  }
  h3 {
    margin: 0 0 0.75rem;
  }
  dl {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 0.3rem 1.5rem;
    margin: 0 0 1rem;
  }
  dt {
    opacity: 0.75;
  }
  dd {
    margin: 0;
    font-variant-numeric: tabular-nums;
  }
  button {
    font: inherit;
    padding: 0.35rem 1rem;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: transparent;
    color: inherit;
    cursor: pointer;
  }
</style>
