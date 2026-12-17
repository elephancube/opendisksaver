<script lang="ts">
  import { api, type VolumeEntry } from '../lib/api';
  import ErrorBanner from '../components/ErrorBanner.svelte';
  import ScanProgress from '../components/ScanProgress.svelte';
  import VolumeList from '../components/VolumeList.svelte';
  import { scan } from '../lib/scan.svelte';
  import { canFastScan } from '../lib/scan';
  import { t } from '../lib/i18n/index.svelte';

  let volumes = $state<VolumeEntry[]>([]);
  let listError = $state<unknown>(null);
  let selected = $state<string | null>(null);
  let cancelling = $state(false);

  const phase = $derived(scan.state.phase);
  const selectedVolume = $derived(volumes.find((v) => v.mountPath === selected));
  const fastAvailable = $derived(canFastScan(selectedVolume));

  $effect(() => {
    api.listVolumes().then(
      (list) => (volumes = list),
      (e: unknown) => (listError = e),
    );
  });

  $effect(() => {
    if (phase !== 'scanning') cancelling = false;
  });

  function start(fast: boolean) {
    if (selected) void scan.start(selected, fast);
  }

  function cancel() {
    cancelling = true;
    void scan.cancel();
  }
</script>

<section>
  <h2>{t('scan.heading')}</h2>
  {#if listError}
    <ErrorBanner error={listError} ondismiss={() => (listError = null)} />
  {/if}

  {#if phase === 'scanning'}
    <ScanProgress
      label={selectedVolume?.info.label || selected || ''}
      snapshot={scan.state.snapshot}
      elapsedMs={scan.elapsedMs}
      {cancelling}
      fast={scan.state.fast}
      fallbackReason={scan.state.fallbackReason}
      classifying={scan.state.classifying}
      oncancel={cancel}
    />
  {:else}
    {#if phase === 'failed' && scan.state.error}
      <ErrorBanner error={scan.state.error} ondismiss={() => scan.dismiss()} />
    {:else if phase === 'cancelled'}
      <p class="notice" role="status">
        {t('scan.cancelledNotice')}
        <button type="button" onclick={() => scan.dismiss()}>{t('scan.dismiss')}</button>
      </p>
    {/if}
    {#if volumes.length === 0}
      <p>{t('scan.noVolumes')}</p>
    {:else}
      <p>{t('scan.selectHint')}</p>
      <VolumeList {volumes} {selected} onselect={(m) => (selected = m)} />
      <div class="actions">
        <button type="button" class="primary" disabled={!selected} onclick={() => start(false)}>
          {t('scan.start')}
        </button>
        <button type="button" disabled={!fastAvailable} onclick={() => start(true)}>
          {t('scan.startFast')}
        </button>
        <p class="hint">
          {selected && !fastAvailable ? t('scan.fastUnavailable') : t('scan.fastHint')}
        </p>
      </div>
    {/if}
  {/if}
</section>

<style>
  .actions {
    margin-top: 1rem;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.75rem;
  }
  .hint {
    flex-basis: 100%;
    margin: 0;
    font-size: 0.85em;
    opacity: 0.75;
  }
  button:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }
  .notice {
    display: flex;
    align-items: center;
    gap: 1rem;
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
  .primary {
    background: var(--accent);
    color: var(--accent-fg);
    border-color: var(--accent);
  }
  .primary:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }
</style>
