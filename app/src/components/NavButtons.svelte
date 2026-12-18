<script lang="ts">
  import { t } from '../lib/i18n/index.svelte';
  import { results } from '../lib/stores/results.svelte';
</script>

<div class="nav" role="group" aria-label={t('nav.label')}>
  <button
    type="button"
    disabled={!results.canBack}
    title={t('nav.backTitle')}
    onclick={() => results.back()}
  >
    <span aria-hidden="true">←</span>
    {t('nav.back')}
  </button>
  <button
    type="button"
    disabled={results.parentNode === null}
    title={t('nav.upTitle')}
    onclick={() => results.up()}
  >
    <span aria-hidden="true">↑</span>
    {t('nav.up')}
  </button>
</div>

<style>
  .nav {
    display: flex;
    gap: 0.35rem;
    flex: none;
  }
  button {
    font: inherit;
    padding: 0.15rem 0.6rem;
    color: inherit;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    cursor: pointer;
  }
  button:disabled {
    opacity: 0.45;
    cursor: default;
  }
</style>
