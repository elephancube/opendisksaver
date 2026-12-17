<script lang="ts">
  import { interruptedTotals } from '../lib/history';
  import { t } from '../lib/i18n/index.svelte';
  import { startupNotice } from '../lib/stores/startup.svelte';
  import { view } from '../lib/stores/view.svelte';

  const totals = $derived(interruptedTotals(startupNotice.report));

  function dismiss() {
    startupNotice.acknowledge().catch(() => {});
  }

  function openHistory() {
    dismiss();
    view.show('history');
  }
</script>

{#if startupNotice.visible}
  <div class="notice" role="alert">
    <span>{t('startup.incomplete', { count: totals.items })}</span>
    <div class="actions">
      <button type="button" class="primary" onclick={openHistory}>
        {t('startup.openHistory')}
      </button>
      <button type="button" onclick={dismiss}>{t('startup.dismiss')}</button>
    </div>
  </div>
{/if}

<style>
  .notice {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 0.75rem;
    margin-bottom: 1rem;
    padding: 0.6rem 1rem;
    background: var(--surface);
    border: 1px solid var(--border);
    border-left: 4px solid var(--danger-fg, #c0392b);
    border-radius: var(--radius);
  }
  .actions {
    display: flex;
    gap: 0.5rem;
  }
  button {
    font: inherit;
    color: inherit;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 0.2rem 0.7rem;
    cursor: pointer;
  }
  button.primary {
    background: var(--accent);
    color: var(--accent-fg);
  }
</style>
