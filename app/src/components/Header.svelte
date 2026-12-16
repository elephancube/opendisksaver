<script lang="ts">
  import { LOCALES, locale, t } from '../lib/i18n/index.svelte';
  import { view, type ViewName } from '../lib/stores/view.svelte';
  import { scan } from '../lib/scan.svelte';
  import { results } from '../lib/stores/results.svelte';

  // The UI process itself never runs elevated (spec 4.1); only the MFT helper does, so the
  // privilege badge reflects the app and the method badge shows how the drive is being read.
  const elevated = false;
  const method = $derived<'walk' | 'mft'>(
    scan.state.phase === 'scanning'
      ? scan.state.fast && !scan.state.fallbackReason
        ? 'mft'
        : 'walk'
      : (results.summary?.method ?? 'walk'),
  );

  const views: ViewName[] = ['scan', 'results'];
</script>

<header>
  <h1>{t('app.title')}</h1>
  <nav aria-label={t('nav.label')}>
    {#each views as name (name)}
      <button
        type="button"
        aria-current={view.value === name ? 'page' : undefined}
        onclick={() => view.show(name)}
      >
        {t(name === 'scan' ? 'nav.scan' : 'nav.results')}
      </button>
    {/each}
  </nav>
  <div class="badges">
    <span class="badge">
      {t(elevated ? 'header.privilege.admin' : 'header.privilege.standard')}
    </span>
    <span class="badge">{t(method === 'walk' ? 'header.method.walk' : 'header.method.mft')}</span>
    <label>
      <span class="visually-hidden">{t('settings.language')}</span>
      <select bind:value={locale.value}>
        {#each LOCALES as code (code)}
          <option value={code}>
            {t(code === 'en' ? 'settings.language.en' : 'settings.language.ja')}
          </option>
        {/each}
      </select>
    </label>
  </div>
</header>

<style>
  header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 1rem;
    padding: 0.6rem 1.25rem;
    background: var(--surface);
    border-bottom: 1px solid var(--border);
  }
  h1 {
    margin: 0;
    font-size: 1.15rem;
  }
  nav {
    display: flex;
    gap: 0.25rem;
  }
  nav button {
    font: inherit;
    color: inherit;
    background: transparent;
    border: 1px solid transparent;
    border-radius: var(--radius);
    padding: 0.3rem 0.8rem;
    cursor: pointer;
  }
  nav button[aria-current='page'] {
    background: var(--accent);
    color: var(--accent-fg);
  }
  .badges {
    margin-left: auto;
    display: flex;
    align-items: center;
    gap: 0.5rem;
  }
  .badge {
    font-size: 0.8rem;
    padding: 0.15rem 0.6rem;
    border: 1px solid var(--border);
    border-radius: 999px;
    background: var(--bg);
  }
  select {
    font: inherit;
    color: inherit;
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 0.2rem 0.4rem;
  }
  :global(.visually-hidden) {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
</style>
