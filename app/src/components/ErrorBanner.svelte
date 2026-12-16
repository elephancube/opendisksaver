<script lang="ts">
  import { errorMessage } from '../lib/errors';
  import { t } from '../lib/i18n/index.svelte';

  let { error, ondismiss }: { error: unknown; ondismiss?: () => void } = $props();

  const message = $derived(errorMessage(error));
</script>

<div class="banner" role="alert">
  <span>{t(message.key, message.params)}</span>
  {#if ondismiss}
    <button type="button" onclick={ondismiss}>{t('error.dismiss')}</button>
  {/if}
</div>

<style>
  .banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 1rem;
    padding: 0.6rem 1rem;
    background: var(--danger-bg);
    color: var(--danger-fg);
    border: 1px solid var(--danger-fg);
    border-radius: var(--radius);
  }
  button {
    font: inherit;
    color: inherit;
    background: transparent;
    border: 1px solid currentColor;
    border-radius: var(--radius);
    padding: 0.2rem 0.6rem;
    cursor: pointer;
  }
</style>
