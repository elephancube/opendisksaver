<script lang="ts">
  import ContextMenu from './components/ContextMenu.svelte';
  import AskAiDialog from './components/AskAiDialog.svelte';
  import HelpDialog from './components/HelpDialog.svelte';
  import SettingsDialog from './components/SettingsDialog.svelte';
  import ScanDialog from './components/ScanDialog.svelte';
  import Header from './components/Header.svelte';
  import StartupNotice from './components/StartupNotice.svelte';
  import DuplicatesView from './views/DuplicatesView.svelte';
  import HistoryView from './views/HistoryView.svelte';
  import ResultsView from './views/ResultsView.svelte';
  import ScanView from './views/ScanView.svelte';
  import { allowsNativeMenu } from './lib/contextMenu';
  import { settings } from './lib/stores/settings.svelte';
  import { startupNotice } from './lib/stores/startup.svelte';
  import { view } from './lib/stores/view.svelte';
  import './app.css';

  $effect(() => {
    void settings.load();
  });
  $effect(() => {
    // A failure only hides the notice; the history screen still shows interrupted items.
    startupNotice.load().catch(() => {});
  });

  let main = $state<HTMLElement | null>(null);
  $effect(() => {
    // Another view starts at its top, not where the previous one was scrolled to.
    void view.value;
    main?.scrollTo(0, 0);
  });

  /** Replace the WebView's default menu (Inspect etc.); text fields keep the native one. */
  function onContextMenu(e: MouseEvent) {
    if (e.target instanceof Element && allowsNativeMenu(e.target)) return;
    e.preventDefault();
  }
</script>

<svelte:window oncontextmenu={onContextMenu} />
<Header />
<main bind:this={main}>
  <StartupNotice />
  {#if view.value === 'scan'}
    <ScanView />
  {:else if view.value === 'duplicates'}
    <DuplicatesView />
  {:else if view.value === 'history'}
    <HistoryView />
  {:else}
    <ResultsView />
  {/if}
</main>
<AskAiDialog />
<ScanDialog />
<SettingsDialog />
<HelpDialog />
<ContextMenu />

<style>
  main {
    flex: 1;
    min-height: 0;
    overflow: auto;
    padding: 1.25rem;
  }
</style>
