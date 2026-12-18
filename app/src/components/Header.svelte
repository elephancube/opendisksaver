<script lang="ts">
  import { t } from '../lib/i18n/index.svelte';
  import { view, type ViewName } from '../lib/stores/view.svelte';
  import { dialogs } from '../lib/stores/dialogs.svelte';
  import { formatStamp, truncateTarget } from '../lib/resultsLabel';
  import { locale } from '../lib/i18n/index.svelte';
  import { results } from '../lib/stores/results.svelte';
  import { settings } from '../lib/stores/settings.svelte';
  import type { Settings } from '../lib/api';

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
    <!-- Icon-only buttons: the name is the accessible label and the tooltip explains it. -->
    <button
      type="button"
      class="icon"
      aria-label={t('nav.history')}
      title={t('header.tip.history')}
      aria-current={view.value === 'history' ? 'page' : undefined}
      onclick={() => view.show('history')}
    >
      <svg viewBox="0 0 24 24" aria-hidden="true">
        <path d="M3 12a9 9 0 1 0 3-6.7" />
        <path d="M3 4v5h5" />
        <path d="M12 7v5l3 2" />
      </svg>
    </button>
    <button
      type="button"
      class="icon"
      aria-label={t('nav.settings')}
      title={t('header.tip.settings')}
      aria-haspopup="dialog"
      onclick={() => dialogs.show('settings')}
    >
      <svg viewBox="0 0 24 24" aria-hidden="true">
        <circle cx="12" cy="12" r="3" />
        <path
          d="M12 2.5v3M12 18.5v3M2.5 12h3M18.5 12h3M5.3 5.3l2.1 2.1M16.6 16.6l2.1 2.1M5.3 18.7l2.1-2.1M16.6 7.4l2.1-2.1"
        />
        <circle cx="12" cy="12" r="6.5" />
      </svg>
    </button>
    <button
      type="button"
      class="icon"
      aria-label={t('nav.help')}
      title={t('header.tip.help')}
      aria-haspopup="dialog"
      onclick={() => dialogs.show('help')}
    >
      <svg viewBox="0 0 24 24" aria-hidden="true">
        <circle cx="12" cy="12" r="9" />
        <path d="M9.5 9.5a2.5 2.5 0 1 1 3.5 2.3c-.6.3-1 .9-1 1.6v.6" />
        <path d="M12 17h.01" />
      </svg>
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
  .icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 2rem;
    height: 2rem;
    padding: 0;
    color: inherit;
    background: transparent;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    cursor: pointer;
  }
  .icon svg {
    width: 1.15rem;
    height: 1.15rem;
    fill: none;
    stroke: currentcolor;
    stroke-width: 2;
    stroke-linecap: round;
    stroke-linejoin: round;
  }
  .icon:hover {
    background: var(--bg);
  }
  .icon[aria-current='page'] {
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
