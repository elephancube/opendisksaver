<script lang="ts">
  import { api, type VolumeEntry } from '../lib/api';
  import ErrorBanner from '../components/ErrorBanner.svelte';
  import { fmt, t } from '../lib/i18n/index.svelte';

  function fsName(kind: VolumeEntry['info']['fsKind']): string {
    return typeof kind === 'string' ? kind.toUpperCase() : kind.other;
  }

  let volumes = $state<VolumeEntry[]>([]);
  let error = $state<unknown>(null);

  $effect(() => {
    api.listVolumes().then(
      (list) => (volumes = list),
      (e: unknown) => (error = e),
    );
  });
</script>

<section>
  <h2>{t('scan.heading')}</h2>
  {#if error}
    <ErrorBanner {error} ondismiss={() => (error = null)} />
  {/if}
  <p>{t('scan.volumeCount', { count: volumes.length })}</p>
  <ul>
    {#each volumes as v (v.mountPath)}
      <li>
        <strong>{v.mountPath} {v.info.label}</strong> ({fsName(v.info.fsKind)}) -
        {#if v.locked}
          {t('scan.volume.locked')}
        {:else}
          {t('scan.volume.free', { free: fmt.bytes(v.info.free), total: fmt.bytes(v.info.total) })}
        {/if}
      </li>
    {/each}
  </ul>
</section>
