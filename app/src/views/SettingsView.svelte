<script lang="ts">
  import { api } from '../lib/api';
  import ErrorBanner from '../components/ErrorBanner.svelte';
  import { defaultTemplates, MAX_TEMPLATES, validateTemplates } from '../lib/askai/providers';
  import { locale, t, type MessageKey } from '../lib/i18n/index.svelte';
  import {
    RANGES,
    fromForm,
    toForm,
    validate,
    type FieldError,
    type FormField,
    type SettingsForm,
  } from '../lib/settings';
  import { settings } from '../lib/stores/settings.svelte';
  import { view } from '../lib/stores/view.svelte';

  let form = $state<SettingsForm | null>(null);
  let saveError = $state<unknown>(null);
  let saved = $state(false);
  let busy = $state(false);

  const forced = $derived(settings.view?.dryRunForced ?? false);
  const errors = $derived(form ? validate(form) : {});
  const templateErrors = $derived(form ? validateTemplates(form.aiTemplates) : []);
  const valid = $derived(
    Object.keys(errors).length === 0 && templateErrors.every((e) => e === null),
  );

  function reload() {
    form = settings.value ? toForm(settings.value) : null;
  }
  $effect(() => {
    // Fill the form once the settings are available; later edits stay local until saved.
    if (form === null) reload();
  });

  function errorText(field: FormField, error: FieldError | undefined): string | null {
    if (!error) return null;
    if (error === 'required') return t('settings.error.required');
    if (error === 'integer') return t('settings.error.integer');
    return t('settings.error.range', {
      min: String(RANGES[field].min),
      max: String(RANGES[field].max),
    });
  }

  async function save() {
    const base = settings.value;
    if (!form || !base || !valid) return;
    busy = true;
    saveError = null;
    saved = false;
    try {
      await settings.save(fromForm(form, base));
      reload();
      saved = true;
    } catch (e) {
      saveError = e;
    } finally {
      busy = false;
    }
  }

  async function resetToDefaults() {
    const defaults = await api.getDefaultSettings();
    form = toForm(defaults.settings);
    saved = false;
  }

  function addTemplate() {
    if (form && form.aiTemplates.length < MAX_TEMPLATES) {
      form.aiTemplates.push({ name: '', url: 'https://' });
    }
  }

  function removeTemplate(index: number) {
    form?.aiTemplates.splice(index, 1);
  }

  function restoreTemplates() {
    if (form) form.aiTemplates = defaultTemplates(locale.value);
  }

  function cancel() {
    reload();
    saved = false;
    saveError = null;
    view.show('scan');
  }
</script>

<section class="settings">
  <h2>{t('settings.heading')}</h2>
  {#if form === null}
    <p>{t('tree.loading')}</p>
  {:else}
    {#if saveError}
      <ErrorBanner error={saveError} ondismiss={() => (saveError = null)} />
    {/if}
    <form
      onsubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <fieldset>
        <legend>{t('settings.language')}</legend>
        <label>
          <span>{t('settings.language')}</span>
          <select bind:value={form.language}>
            <option value="system">{t('settings.language.system')}</option>
            <option value="en">{t('settings.language.en')}</option>
            <option value="ja">{t('settings.language.ja')}</option>
          </select>
        </label>
      </fieldset>

      <fieldset>
        <legend>{t('settings.review.heading')}</legend>
        <p class="hint">{t('settings.review.hint')}</p>
        <label>
          <span>{t('settings.review.age')}</span>
          <input type="number" step="1" bind:value={form.reviewAgeDays} />
          <span class="unit">{t('settings.unit.days')}</span>
        </label>
        {#if errors.reviewAgeDays}
          <p class="error" role="alert">{errorText('reviewAgeDays', errors.reviewAgeDays)}</p>
        {/if}
        <label>
          <span>{t('settings.review.size')}</span>
          <input type="number" step="any" bind:value={form.reviewSizeGiB} />
          <span class="unit">GiB</span>
        </label>
        {#if errors.reviewSizeGiB}
          <p class="error" role="alert">{errorText('reviewSizeGiB', errors.reviewSizeGiB)}</p>
        {/if}
      </fieldset>

      <fieldset>
        <legend>{t('settings.bulk.heading')}</legend>
        <p class="hint">{t('settings.bulk.hint')}</p>
        <label>
          <span>{t('settings.bulk.count')}</span>
          <input type="number" step="1" bind:value={form.bulkCount} />
          <span class="unit">{t('settings.unit.items')}</span>
        </label>
        {#if errors.bulkCount}
          <p class="error" role="alert">{errorText('bulkCount', errors.bulkCount)}</p>
        {/if}
        <label>
          <span>{t('settings.bulk.size')}</span>
          <input type="number" step="any" bind:value={form.bulkSizeGiB} />
          <span class="unit">GiB</span>
        </label>
        {#if errors.bulkSizeGiB}
          <p class="error" role="alert">{errorText('bulkSizeGiB', errors.bulkSizeGiB)}</p>
        {/if}
      </fieldset>

      <fieldset>
        <legend>{t('settings.duplicates.heading')}</legend>
        <label>
          <span>{t('settings.duplicates.minSize')}</span>
          <input type="number" step="any" bind:value={form.duplicateMinMiB} />
          <span class="unit">MiB</span>
        </label>
        <p class="hint">{t('settings.duplicates.hint')}</p>
        {#if errors.duplicateMinMiB}
          <p class="error" role="alert">{errorText('duplicateMinMiB', errors.duplicateMinMiB)}</p>
        {/if}
      </fieldset>

      <fieldset>
        <legend>{t('settings.dryRun.heading')}</legend>
        <label class="check">
          <input
            type="checkbox"
            disabled={forced}
            checked={forced || form.dryRun}
            onchange={(e) => (form!.dryRun = e.currentTarget.checked)}
          />
          <span>{t('settings.dryRun.label')}</span>
        </label>
        <p class="hint">{t('settings.dryRun.hint')}</p>
        {#if forced}
          <p class="notice" role="status">{t('settings.dryRun.forced')}</p>
        {/if}
      </fieldset>

      <fieldset>
        <legend>{t('settings.journal.heading')}</legend>
        <label>
          <span>{t('settings.journal.retention')}</span>
          <input type="number" step="1" bind:value={form.journalRetentionDays} />
          <span class="unit">{t('settings.unit.days')}</span>
        </label>
        {#if errors.journalRetentionDays}
          <p class="error" role="alert">
            {errorText('journalRetentionDays', errors.journalRetentionDays)}
          </p>
        {/if}
      </fieldset>

      <fieldset>
        <legend>{t('settings.followUp.heading')}</legend>
        <label>
          <span>{t('settings.followUp.minutes')}</span>
          <input type="number" step="1" bind:value={form.followUpMinutes} />
          <span class="unit">{t('settings.unit.minutes')}</span>
        </label>
        <p class="hint">{t('settings.followUp.hint')}</p>
        {#if errors.followUpMinutes}
          <p class="error" role="alert">
            {errorText('followUpMinutes', errors.followUpMinutes)}
          </p>
        {/if}
      </fieldset>

      <fieldset>
        <legend>{t('settings.ai.heading')}</legend>
        <label class="check">
          <input type="checkbox" bind:checked={form.aiFileNameOnly} />
          <span>{t('settings.ai.fileNameOnly')}</span>
        </label>
        <p class="hint">{t('settings.ai.hint')}</p>
        {#each form.aiTemplates as tpl, i (i)}
          <div class="template">
            <input
              type="text"
              class="tpl-name"
              aria-label={t('settings.ai.name')}
              placeholder={t('settings.ai.name')}
              bind:value={tpl.name}
            />
            <input
              type="text"
              class="tpl-url"
              aria-label={t('settings.ai.url')}
              placeholder="https://example.com/?q={'{query}'}"
              spellcheck="false"
              bind:value={tpl.url}
            />
            <button type="button" onclick={() => removeTemplate(i)}>
              {t('settings.ai.remove')}
            </button>
          </div>
          {#if templateErrors[i]}
            <p class="error" role="alert">
              {t(`settings.ai.error.${templateErrors[i]}` as MessageKey)}
            </p>
          {/if}
        {/each}
        <div class="actions">
          <button type="button" onclick={addTemplate}>{t('settings.ai.add')}</button>
          <button type="button" onclick={restoreTemplates}>{t('settings.ai.restore')}</button>
        </div>
      </fieldset>

      <div class="actions">
        <button type="submit" class="primary" disabled={!valid || busy}>
          {t('settings.save')}
        </button>
        <button type="button" onclick={cancel}>{t('settings.cancel')}</button>
        <button type="button" onclick={() => void resetToDefaults()}>
          {t('settings.reset')}
        </button>
        {#if saved}
          <span role="status">{t('settings.saved')}</span>
        {/if}
      </div>
    </form>
  {/if}
</section>

<style>
  .settings {
    max-width: 40rem;
  }
  h2 {
    margin-top: 0;
  }
  form {
    display: flex;
    flex-direction: column;
    gap: 1rem;
  }
  fieldset {
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--surface);
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
  }
  label {
    display: flex;
    align-items: center;
    gap: 0.5rem;
  }
  label > span:first-child {
    flex: 1;
  }
  input[type='number'] {
    width: 9rem;
  }
  input,
  select {
    font: inherit;
    color: inherit;
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 0.2rem 0.4rem;
  }
  .template {
    display: flex;
    gap: 0.5rem;
  }
  .tpl-name {
    width: 9rem;
  }
  .tpl-url {
    flex: 1;
    min-width: 0;
  }
  .unit {
    min-width: 3.5rem;
  }
  .check {
    gap: 0.5rem;
  }
  .hint {
    margin: 0;
    font-size: 0.85rem;
    opacity: 0.8;
  }
  .error {
    margin: 0;
    font-size: 0.85rem;
    color: var(--danger, #c0392b);
  }
  .notice {
    margin: 0;
    padding: 0.5rem 0.75rem;
    border: 1px solid var(--border);
    border-left: 4px solid var(--accent);
    border-radius: var(--radius);
  }
  .actions {
    display: flex;
    align-items: center;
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
