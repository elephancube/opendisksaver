<script lang="ts">
  import type { Snippet } from 'svelte';
  import { t } from '../lib/i18n/index.svelte';

  let {
    open,
    title,
    onclose,
    children,
  }: { open: boolean; title: string; onclose: () => void; children: Snippet } = $props();

  let dialog: HTMLDialogElement;
  const titleId = `modal-title-${Math.random().toString(36).slice(2)}`;

  // The native dialog gives the focus trap, Esc handling and inert background; focus returns
  // to the previously focused element when it closes.
  $effect(() => {
    if (open && !dialog.open) dialog.showModal();
    else if (!open && dialog.open) dialog.close();
  });

  function ondialogclose() {
    // Closing from code (open=false) also fires this event; only a user close matters.
    if (open) onclose();
  }

  function onbackdrop(e: MouseEvent) {
    // A click on the dialog box itself (not its content) is a click on the backdrop.
    if (e.target === dialog) onclose();
  }
</script>

<dialog bind:this={dialog} aria-labelledby={titleId} onclose={ondialogclose} onclick={onbackdrop}>
  {#if open}
    <div class="box">
      <header>
        <h2 id={titleId}>{title}</h2>
        <button type="button" class="close" aria-label={t('modal.close')} onclick={onclose}>
          <span aria-hidden="true">✕</span>
        </button>
      </header>
      <div class="body">{@render children()}</div>
    </div>
  {/if}
</dialog>

<style>
  dialog {
    width: min(44rem, calc(100vw - 2rem));
    max-height: calc(100vh - 3rem);
    padding: 0;
    color: var(--fg);
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--radius);
  }
  dialog::backdrop {
    background: rgb(0 0 0 / 0.45);
  }
  .box {
    display: flex;
    flex-direction: column;
    max-height: calc(100vh - 3rem);
  }
  header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0.6rem 1rem;
    background: var(--surface);
    border-bottom: 1px solid var(--border);
  }
  h2 {
    margin: 0;
    font-size: 1.1rem;
  }
  .close {
    font: inherit;
    color: inherit;
    background: transparent;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 0.1rem 0.5rem;
    cursor: pointer;
  }
  .body {
    padding: 1rem;
    overflow: auto;
  }
</style>
