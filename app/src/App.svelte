<script lang="ts">
  import Header from './components/Header.svelte';
  import ResultsView from './views/ResultsView.svelte';
  import ScanView from './views/ScanView.svelte';
  import SettingsView from './views/SettingsView.svelte';
  import { settings } from './lib/stores/settings.svelte';
  import { view } from './lib/stores/view.svelte';
  import './app.css';

  $effect(() => {
    void settings.load();
  });
</script>

<Header />
<main>
  {#if view.value === 'scan'}
    <ScanView />
  {:else if view.value === 'settings'}
    <SettingsView />
  {:else}
    <ResultsView />
  {/if}
</main>

<style>
  main {
    padding: 1.25rem;
  }
</style>
