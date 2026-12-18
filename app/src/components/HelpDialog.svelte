<script lang="ts">
  import Modal from './Modal.svelte';
  import { api } from '../lib/api';
  import { t, type MessageKey } from '../lib/i18n/index.svelte';
  import { dialogs } from '../lib/stores/dialogs.svelte';

  const open = $derived(dialogs.open === 'help');
  let version = $state<string | null>(null);

  $effect(() => {
    if (open && version === null) {
      api.appInfo().then(
        (info) => (version = info.version),
        () => {},
      );
    }
  });

  const steps = [1, 2, 3, 4].map((n) => `help.how.${n}` as MessageKey);
  const features = [1, 2, 3, 4, 5, 6, 7].map((n) => `help.features.${n}` as MessageKey);

  function openProject() {
    api.openProjectPage().catch(() => {});
  }
</script>

<Modal {open} title={t('help.title')} onclose={dialogs.close}>
  <h3>{t('help.how.heading')}</h3>
  <ol>
    {#each steps as key (key)}<li>{t(key)}</li>{/each}
  </ol>
  <p class="note">{t('help.how.dryRun')}</p>
  <h3>{t('help.features.heading')}</h3>
  <ul>
    {#each features as key (key)}<li>{t(key)}</li>{/each}
  </ul>
  <p class="foot">
    <button type="button" class="link" onclick={openProject}>{t('help.github')}</button>
    {#if version}<span>{t('help.version', { version })}</span>{/if}
  </p>
</Modal>

<style>
  h3 {
    margin: 0.75rem 0 0.25rem;
    font-size: 1rem;
  }
  h3:first-child {
    margin-top: 0;
  }
  ol,
  ul {
    margin: 0;
    padding-left: 1.4rem;
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
  }
  .note {
    margin: 0.5rem 0 0;
    padding: 0.5rem 0.75rem;
    background: var(--surface);
    border: 1px solid var(--border);
    border-left: 4px solid var(--accent);
    border-radius: var(--radius);
  }
  .foot {
    display: flex;
    justify-content: space-between;
    align-items: center;
    margin: 1rem 0 0;
    opacity: 0.9;
  }
  .link {
    font: inherit;
    color: var(--accent);
    background: none;
    border: none;
    padding: 0;
    text-decoration: underline;
    cursor: pointer;
  }
</style>
