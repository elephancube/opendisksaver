<script lang="ts">
  import { itemMenu } from '../lib/itemMenu';
  import { results } from '../lib/stores/results.svelte';

  // A folder path in the verdict panels: click opens it in the folder tree and treemap below,
  // right-click offers "Open in Explorer". Without a scan node it stays plain text.
  let {
    node,
    path,
    parens = false,
  }: { node: number | null; path: string; parens?: boolean } = $props();

  const text = $derived(parens ? `(${path})` : path);

  function show() {
    if (node === null) return;
    results.focus(node);
    results.select(node);
  }
</script>

{#if node !== null}
  <button
    type="button"
    class="link"
    title={path}
    onclick={show}
    use:itemMenu={{ scanId: results.scanId, node }}
  >
    {text}
  </button>
{:else}
  <span class="plain" title={path}>{text}</span>
{/if}

<style>
  .link,
  .plain {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 100%;
  }
  .link {
    padding: 0;
    border: 0;
    background: none;
    color: var(--accent);
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  .link:hover {
    text-decoration: underline;
  }
  .plain {
    opacity: 0.75;
  }
</style>
