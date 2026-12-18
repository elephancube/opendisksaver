<script lang="ts">
  import { t } from '../lib/i18n/index.svelte';
  import { view, type ViewName } from '../lib/stores/view.svelte';
  import { dialogs } from '../lib/stores/dialogs.svelte';
  import { formatStamp, truncateTarget } from '../lib/resultsLabel';
  import { locale } from '../lib/i18n/index.svelte';
  import { scan } from '../lib/scan.svelte';
  import { results } from '../lib/stores/results.svelte';
  import { settings } from '../lib/stores/settings.svelte';
  import type { Settings } from '../lib/api';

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
  const languages: Settings['language'][] = ['system', 'en', 'ja'];
  const languageKey = {
    system: 'header.language.system',
    en: 'settings.language.en',
    ja: 'settings.language.ja',
  } as const;

  const dryRun = $derived(settings.view);
  const dryRunTitle = $derived(
    dryRun?.dryRunForced
      ? t('header.dryRun.forcedTitle')
      : dryRun?.effectiveDryRun
        ? t('header.dryRun.onTitle')
        : t('header.dryRun.offTitle'),
  );

  /** Nav label of the results step: whether a result exists, when it was made and of what. */
  const resultsLabel = $derived(
    results.scanId !== null && results.summary
      ? t('nav.results.with', {
          stamp: formatStamp(locale.value, results.summary.finishedAtMs),
          target: truncateTarget(results.target || results.summary.volumeLabel),
        })
      : t('nav.results.none'),
  );
  const resultsTitle = $derived(
    results.scanId !== null && results.summary
      ? t('nav.results.with', {
          stamp: formatStamp(locale.value, results.summary.finishedAtMs),
          target: results.target || results.summary.volumeLabel,
        })
      : undefined,
  );

  function changeLanguage(e: Event & { currentTarget: HTMLSelectElement }) {
    // The UI switches immediately; a failed save only means it is not remembered.
    settings.setLanguage(e.currentTarget.value as Settings['language']).catch(() => {});
  }
</script>

<header>
  <h1>{t('app.title')}</h1>
  <nav aria-label={t('nav.label')}>
    <ol>
      {#each views as name, i (name)}
        <li>
          {#if i > 0}<span class="sep" aria-hidden="true">›</span>{/if}
          <button
            type="button"
            aria-current={view.value === name ? 'step' : undefined}
            title={name === 'results' ? resultsTitle : undefined}
            onclick={() => view.show(name)}
          >
            <span class="num" aria-hidden="true">{i + 1}</span>
            <span class="text">{name === 'scan' ? t('nav.scan') : resultsLabel}</span>
          </button>
        </li>
      {/each}
    </ol>
  </nav>
  <div class="badges">
    <span class="badge">
      {t(elevated ? 'header.privilege.admin' : 'header.privilege.standard')}
    </span>
    <span class="badge">{t(method === 'walk' ? 'header.method.walk' : 'header.method.mft')}</span>
    {#if dryRun}
      <button
        type="button"
        class="badge dry"
        class:off={!dryRun.effectiveDryRun}
        title={dryRunTitle}
        onclick={() => dialogs.show('settings')}
      >
        {#if dryRun.dryRunForced}<span aria-hidden="true">🔒</span>{/if}
        {t(dryRun.effectiveDryRun ? 'header.dryRun.on' : 'header.dryRun.off')}
      </button>
    {/if}
    <label>
      <span class="visually-hidden">{t('settings.language')}</span>
      <select value={settings.value?.language ?? 'system'} onchange={changeLanguage}>
        {#each languages as code (code)}
          <option value={code}>{t(languageKey[code])}</option>
        {/each}
      </select>
    </label>
    <button
      type="button"
      class="gear"
      aria-current={view.value === 'history' ? 'page' : undefined}
      onclick={() => view.show('history')}
    >
      {t('nav.history')}
    </button>
    <button
      type="button"
      class="gear"
      aria-haspopup="dialog"
      onclick={() => dialogs.show('settings')}
    >
      <span aria-hidden="true">⚙</span>
      {t('nav.settings')}
    </button>
    <button type="button" class="gear" aria-haspopup="dialog" onclick={() => dialogs.show('help')}>
      <span aria-hidden="true">?</span>
      {t('nav.help')}
    </button>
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
  nav ol {
    display: flex;
    align-items: center;
    gap: 0.25rem;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  nav li {
    display: flex;
    align-items: center;
    gap: 0.25rem;
  }
  .sep {
    opacity: 0.6;
    font-size: 1.2rem;
  }
  nav button {
    display: flex;
    align-items: center;
    gap: 0.4rem;
    max-width: 22rem;
    font: inherit;
    color: inherit;
    background: transparent;
    border: 1px solid var(--border);
    border-radius: 999px;
    padding: 0.2rem 0.8rem 0.2rem 0.3rem;
    cursor: pointer;
  }
  nav .num {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 1.4rem;
    height: 1.4rem;
    border-radius: 50%;
    font-size: 0.8rem;
    font-weight: 600;
    border: 1px solid currentcolor;
  }
  nav .text {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  nav button[aria-current='step'] {
    background: var(--accent);
    color: var(--accent-fg);
    border-color: var(--accent);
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
  .dry {
    font: inherit;
    font-size: 0.8rem;
    color: inherit;
    cursor: pointer;
    border-color: var(--accent);
  }
  .dry.off {
    background: var(--danger-bg);
    color: var(--danger-fg);
    border-color: var(--danger-fg);
    font-weight: 600;
  }
  .gear {
    font: inherit;
    color: inherit;
    background: transparent;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 0.2rem 0.7rem;
    cursor: pointer;
  }
  .gear[aria-current='page'] {
    background: var(--accent);
    color: var(--accent-fg);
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
