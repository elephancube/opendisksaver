<script lang="ts">
  import { api, type Crumb } from '../lib/api';
  import { isBackendError } from '../lib/errors';
  import { t } from '../lib/i18n/index.svelte';
  import { results } from '../lib/stores/results.svelte';

  let crumbs = $state.raw<Crumb[]>([]);

  $effect(() => {
    const scanId = results.scanId;
    const node = results.focusNode;
    if (scanId === null) {
      crumbs = [];
      return;
    }
    let cancelled = false;
    api
      .getBreadcrumbs(scanId, node)
      .then((list) => {
        if (!cancelled) crumbs = list;
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        crumbs = [];
        if (isBackendError(e) && e.code === 'scan.stale') results.clear();
      });
    return () => {
      cancelled = true;
    };
  });
</script>

<nav class="crumbs" aria-label={t('results.breadcrumbs')}>
  <ol>
    {#each crumbs as crumb, i (crumb.id)}
      <li>
        {#if i === crumbs.length - 1}
          <span aria-current="location">{crumb.name}</span>
        {:else}
          <button type="button" onclick={() => results.focus(crumb.id)}>{crumb.name}</button>
          <span class="sep" aria-hidden="true">›</span>
        {/if}
      </li>
    {/each}
  </ol>
</nav>

<style>
  ol {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.25rem;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  li {
    display: inline-flex;
    align-items: center;
    gap: 0.25rem;
  }
  button {
    font: inherit;
    padding: 0.1rem 0.3rem;
    border: 0;
    background: none;
    color: var(--accent);
    cursor: pointer;
    border-radius: var(--radius);
  }
  button:hover {
    text-decoration: underline;
  }
  .sep {
    opacity: 0.6;
  }
  [aria-current] {
    font-weight: 600;
  }
</style>
