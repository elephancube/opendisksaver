<script lang="ts">
  import Header from './components/Header.svelte';
  import ResultsView from './views/ResultsView.svelte';
  import ScanView from './views/ScanView.svelte';
  import { view } from './lib/stores/view.svelte';
  import './app.css';
</script>

<Header />
<main>
  {#if view.value === 'scan'}
    <ScanView />
  {:else}
    <ResultsView />
  {/if}
</main>

<style>
  main {
    padding: 1.25rem;
  }
</style>
