<script lang="ts">
  import { api } from '../lib/api';
  import { buildQuestion } from '../lib/askai/question';
  import { MAX_QUESTION_LENGTH, countCodePoints, planOpen } from '../lib/askai/query';
  import { copyToClipboard, sendQuestion } from '../lib/askai/send';
  import { locale, t } from '../lib/i18n/index.svelte';
  import { askAi } from '../lib/stores/askai.svelte';
  import { settings } from '../lib/stores/settings.svelte';

  /** "Ask AI" dialog: first-use notice, editable question, then copy and open (spec 11). */
  const item = $derived(askAi.item);
  const templates = $derived(settings.value?.ai_templates ?? []);
  const consented = $derived(settings.value?.ai_consent ?? false);

  let fileNameOnly = $state(false);
  let providerIndex = $state(0);
  let question = $state('');
  let busy = $state(false);
  let errorKey = $state<'askai.error.open' | 'askai.error.save' | null>(null);
  let result = $state<{ pasteOnly: boolean; copyFailed: boolean } | null>(null);

  // A new item starts from the saved default for "file name only".
  $effect(() => {
    if (item) {
      fileNameOnly = settings.value?.ai_file_name_only ?? false;
      providerIndex = 0;
      errorKey = null;
      result = null;
    }
  });
  // The text follows the item, the option and the UI language; editing it is up to the user.
  $effect(() => {
    if (item) question = buildQuestion(item, { lang: locale.value, fileNameOnly });
  });

  const template = $derived(templates[providerIndex] ?? templates[0] ?? null);
  const length = $derived(countCodePoints(question));
  const pasteOnly = $derived(
    template ? (planOpen(template.url, question)?.pasteOnly ?? false) : false,
  );

  async function accept() {
    const base = settings.value;
    if (!base) return;
    busy = true;
    errorKey = null;
    try {
      await settings.save({ ...base, ai_consent: true });
    } catch {
      errorKey = 'askai.error.save';
    } finally {
      busy = false;
    }
  }

  async function copyAndOpen() {
    if (!template || question.trim() === '') return;
    busy = true;
    errorKey = null;
    result = null;
    try {
      result = await sendQuestion(
        { copy: copyToClipboard, open: (url) => api.openExternalUrl(url) },
        template.url,
        question,
      );
    } catch {
      errorKey = 'askai.error.open';
    } finally {
      busy = false;
    }
  }

  function onkeydown(e: KeyboardEvent) {
    if (item && e.key === 'Escape') askAi.close();
  }
</script>

<svelte:window {onkeydown} />

{#if item}
  <div class="backdrop" role="presentation">
    <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="askai-title">
      <h2 id="askai-title">{t('askai.title')}</h2>
      {#if !consented}
        <h3>{t('askai.consent.heading')}</h3>
        <p>{t('askai.consent.body')}</p>
        {#if errorKey}
          <p class="error" role="alert">{t(errorKey)}</p>
        {/if}
        <div class="actions">
          <button type="button" class="primary" disabled={busy} onclick={() => void accept()}>
            {t('askai.consent.accept')}
          </button>
          <button type="button" onclick={() => askAi.close()}>{t('askai.cancel')}</button>
        </div>
      {:else if templates.length === 0}
        <p>{t('askai.noServices')}</p>
        <div class="actions">
          <button type="button" onclick={() => askAi.close()}>{t('askai.cancel')}</button>
        </div>
      {:else}
        <label class="row">
          <span>{t('askai.service')}</span>
          <select bind:value={providerIndex}>
            {#each templates as tpl, i (i)}
              <option value={i}>{tpl.name}</option>
            {/each}
          </select>
        </label>
        <label class="check">
          <input type="checkbox" bind:checked={fileNameOnly} />
          <span>{t('askai.fileNameOnly')}</span>
        </label>
        <label class="col">
          <span>{t('askai.question')}</span>
          <textarea rows="12" bind:value={question}></textarea>
        </label>
        <p class="hint" class:over={length > MAX_QUESTION_LENGTH}>
          {t('askai.length', { count: length, max: MAX_QUESTION_LENGTH })}
        </p>
        {#if pasteOnly}
          <p class="notice" role="status">{t('askai.pasteOnly')}</p>
        {/if}
        <p class="hint">{t('askai.answerNote')}</p>
        {#if errorKey}
          <p class="error" role="alert">{t(errorKey)}</p>
        {/if}
        {#if result}
          <p class="notice" role="status">
            {result.copyFailed
              ? t('askai.copyFailed')
              : result.pasteOnly
                ? t('askai.pasteOnlyDone')
                : t('askai.opened')}
          </p>
        {/if}
        <div class="actions">
          <button
            type="button"
            class="primary"
            disabled={busy || question.trim() === ''}
            onclick={() => void copyAndOpen()}
          >
            {t('askai.copyOpen')}
          </button>
          <button type="button" onclick={() => askAi.close()}>{t('askai.close')}</button>
        </div>
      {/if}
    </div>
  </div>
{/if}

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    background: rgba(0, 0, 0, 0.45);
    display: flex;
    align-items: center;
    justify-content: center;
    z-index: 100;
  }
  .dialog {
    background: var(--bg);
    color: inherit;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 1rem 1.25rem;
    width: min(42rem, 92vw);
    max-height: 90vh;
    overflow: auto;
    display: flex;
    flex-direction: column;
    gap: 0.6rem;
  }
  h2,
  h3 {
    margin: 0;
  }
  p {
    margin: 0;
  }
  .row,
  .check {
    display: flex;
    align-items: center;
    gap: 0.5rem;
  }
  .col {
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
  }
  textarea,
  select {
    font: inherit;
    color: inherit;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 0.3rem 0.4rem;
  }
  textarea {
    resize: vertical;
    font-family: ui-monospace, Consolas, monospace;
    font-size: 0.9rem;
  }
  .hint {
    font-size: 0.85rem;
    opacity: 0.8;
  }
  .hint.over {
    color: var(--danger-fg);
    opacity: 1;
  }
  .error {
    color: var(--danger-fg);
  }
  .notice {
    padding: 0.5rem 0.75rem;
    border: 1px solid var(--border);
    border-left: 4px solid var(--accent);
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
    padding: 0.3rem 0.9rem;
    cursor: pointer;
  }
  button.primary {
    background: var(--accent);
    color: var(--accent-fg);
  }
  button:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }
</style>
