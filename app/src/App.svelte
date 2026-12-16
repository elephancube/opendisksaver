<script lang="ts">
  import { LOCALES, fmt, locale, t } from './lib/i18n/index.svelte';
</script>

<main>
  <h1>{t('app.title')}</h1>
  <p>{t('app.subtitle')}</p>
  <label>
    {t('settings.language')}
    <select bind:value={locale.value}>
      {#each LOCALES as code (code)}
        <option value={code}>
          {t(code === 'en' ? 'settings.language.en' : 'settings.language.ja')}
        </option>
      {/each}
    </select>
  </label>
  <p>
    {t('demo.itemCount', { count: 3 })} / {t('demo.freeSpace', {
      size: fmt.bytes(1.5 * 1024 ** 3),
    })}
  </p>
</main>

<style>
  main {
    font-family: system-ui, sans-serif;
    padding: 2rem;
  }
</style>
