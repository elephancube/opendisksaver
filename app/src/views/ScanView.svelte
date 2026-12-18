<script lang="ts">
  import { api, type VolumeEntry } from '../lib/api';
  import ErrorBanner from '../components/ErrorBanner.svelte';
  import VolumeList from '../components/VolumeList.svelte';
  import { scan } from '../lib/scan.svelte';
  import { canFastScan } from '../lib/scan';
  import { t } from '../lib/i18n/index.svelte';
  // The app icon master (same file the installer icons are built from).
  import appIcon from '../../src-tauri/icons/icon.svg?url';

  let volumes = $state<VolumeEntry[]>([]);
  let listError = $state<unknown>(null);
  let selected = $state<string | null>(null);

  const phase = $derived(scan.state.phase);
  const selectedVolume = $derived(volumes.find((v) => v.mountPath === selected));
  const fastAvailable = $derived(canFastScan(selectedVolume));

  $effect(() => {
    api.listVolumes().then(
      (list) => (volumes = list),
      (e: unknown) => (listError = e),
    );
  });

  function start(fast: boolean) {
    if (selected) void scan.start(selected, fast);
  }
</script>

<div class="layout">
  <section>
    <h2>{t('scan.heading')}</h2>
    {#if listError}
      <ErrorBanner error={listError} ondismiss={() => (listError = null)} />
    {/if}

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
  </section>
  <img class="hero" src={appIcon} alt="" aria-hidden="true" />
</div>

<style>
  .layout {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    align-items: center;
    gap: 2.5rem;
  }
  .hero {
    width: clamp(180px, 24vw, 320px);
    height: auto;
    user-select: none;
    pointer-events: none;
  }
  /* Narrow windows: the list gets the whole width. */
  @media (max-width: 900px) {
    .layout {
      grid-template-columns: minmax(0, 1fr);
    }
    .hero {
      display: none;
    }
  }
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
