<script lang="ts">
  import { api, type VolumeInfo } from '../lib/api';
  import ErrorBanner from '../components/ErrorBanner.svelte';
  import { fmt, t } from '../lib/i18n/index.svelte';

  let volumes = $state<VolumeInfo[]>([]);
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
    {#each volumes as v (v.id)}
      <li>
        <strong>{v.id} {v.label}</strong> ({v.fsKind}) -
        {#if v.locked}
          {t('scan.volume.locked')}
        {:else}
          {t('scan.volume.free', { free: fmt.bytes(v.free), total: fmt.bytes(v.total) })}
        {/if}
      </li>
    {/each}
  </ul>
</section>
