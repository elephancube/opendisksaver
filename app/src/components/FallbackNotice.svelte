<script lang="ts">
  import { t, type MessageKey } from '../lib/i18n/index.svelte';

  /** Non-blocking notice that the fast scan was replaced by the standard scan. */
  let { reason }: { reason: string } = $props();
</script>

<p class="notice" role="status">
  {t(`scan.fallback.${reason}` as MessageKey)}
</p>

<style>
  .notice {
    margin: 0 0 0.75rem;
    padding: 0.5rem 0.75rem;
    background: var(--surface);
    border: 1px solid var(--border);
    border-left: 4px solid var(--accent);
    border-radius: var(--radius);
  }
</style>
