<script lang="ts">
  import { api, type VolumeEntry } from '../lib/api';
  import ErrorBanner from '../components/ErrorBanner.svelte';
  import ScanProgress from '../components/ScanProgress.svelte';
  import VolumeList from '../components/VolumeList.svelte';
  import { scan } from '../lib/scan.svelte';
  import { t } from '../lib/i18n/index.svelte';

  let volumes = $state<VolumeEntry[]>([]);
  let listError = $state<unknown>(null);
  let selected = $state<string | null>(null);
  let cancelling = $state(false);

  const phase = $derived(scan.state.phase);
  const selectedVolume = $derived(volumes.find((v) => v.mountPath === selected));

  $effect(() => {
    api.listVolumes().then(
      (list) => (volumes = list),
      (e: unknown) => (listError = e),
    );
  });

  $effect(() => {
    if (phase !== 'scanning') cancelling = false;
  });

  function start() {
    if (selected) void scan.start(selected);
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
        <button type="button" class="primary" disabled={!selected} onclick={start}>
          {t('scan.start')}
        </button>
      </div>
    {/if}
  {/if}
</section>

<style>
  .actions {
    margin-top: 1rem;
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
