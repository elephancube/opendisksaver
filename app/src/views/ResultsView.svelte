<script lang="ts">
  import Breadcrumbs from '../components/Breadcrumbs.svelte';
  import FolderTree from '../components/FolderTree.svelte';
  import SizeModeToggle from '../components/SizeModeToggle.svelte';
  import Treemap from '../components/Treemap.svelte';
  import { t } from '../lib/i18n/index.svelte';
  import { results } from '../lib/stores/results.svelte';
</script>

<section class="results">
  <h2 class="visually-hidden">{t('results.heading')}</h2>
  {#if results.scanId === null}
    <p class="empty">{t('results.empty')}</p>
  {:else}
    <div class="toolbar">
      <Breadcrumbs />
      <SizeModeToggle />
    </div>
    <div class="panes">
      <div class="tree-pane"><FolderTree /></div>
      <div class="map-pane" aria-label={t('results.treemapLabel')}>
        <Treemap />
      </div>
    </div>
  {/if}
</section>

<style>
  .results {
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
    height: calc(100vh - 7rem);
    min-height: 20rem;
  }
  .toolbar {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 1rem;
  }
  .panes {
    display: grid;
    grid-template-columns: minmax(20rem, 2fr) 3fr;
    gap: 0.75rem;
    flex: 1;
    min-height: 0;
  }
  .tree-pane,
  .map-pane {
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
  }
  .empty {
    opacity: 0.8;
  }
</style>
