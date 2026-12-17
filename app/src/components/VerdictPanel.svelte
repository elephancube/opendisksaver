<script lang="ts">
  import { api, type RuleFolder, type RuleGroup, type VerdictSummary } from '../lib/api';
  import type { SizeTally } from '../lib/bindings/SizeTally';
  import type { KeepBreakdown } from '../lib/bindings/KeepBreakdown';
  import { fmt, locale, t, type MessageKey } from '../lib/i18n/index.svelte';
  import { results } from '../lib/stores/results.svelte';
  import { selection } from '../lib/stores/selection.svelte';
  import ErrorBanner from './ErrorBanner.svelte';

  /** Folders loaded per click in a rule group. */
  const FOLDER_PAGE = 20;
  /** Verdicts shown as cards (Unclassified is only shown in the tree, spec §7). */
  const CARDS = ['onlineOnlyCandidate', 'safeToDelete', 'review', 'keep'] as const;
  const KEEP_KINDS: (keyof KeepBreakdown)[] = [
    'denied',
    'unregisteredSyncFolder',
    'syncFolder',
    'cloudPlaceholder',
    'notIndividuallyScanned',
  ];

  let summary = $state.raw<VerdictSummary | null>(null);
  let groups = $state.raw<RuleGroup[]>([]);
  let error = $state<unknown>(null);
  /** Loaded folders per expanded rule id. */
  let folders = $state.raw<ReadonlyMap<string, { items: RuleFolder[]; total: number }>>(new Map());

  $effect(() => {
    const scanId = results.scanId;
    summary = null;
    groups = [];
    folders = new Map();
    error = null;
    if (scanId === null) return;
    let stale = false;
    Promise.all([api.getVerdictSummary(scanId), api.getRuleGroups(scanId)]).then(
      ([s, g]) => {
        if (stale) return;
        summary = s;
        groups = g;
      },
      (e: unknown) => {
        if (!stale) error = e;
      },
    );
    return () => {
      stale = true;
    };
  });

  function size(tally: SizeTally): number {
    return results.sizeMode === 'logical' ? tally.logical : tally.allocated;
  }

  function totalOf(verdict: string): SizeTally | undefined {
    return summary?.totals.find((x) => x.verdict === verdict)?.tally;
  }

  function description(g: RuleGroup): string {
    return locale.value === 'ja' && g.descriptionJa ? g.descriptionJa : g.descriptionEn;
  }

  async function loadFolders(ruleId: string) {
    const scanId = results.scanId;
    if (scanId === null) return;
    const have = folders.get(ruleId);
    const offset = have?.items.length ?? 0;
    try {
      const page = await api.getRuleFolders(scanId, ruleId, offset, FOLDER_PAGE);
      if (results.scanId !== scanId) return;
      const entry = { items: [...(have?.items ?? []), ...page.items], total: page.total };
      folders = new Map([...folders, [ruleId, entry]]);
    } catch (e) {
      error = e;
    }
  }

  function hideFolders(ruleId: string) {
    folders = new Map([...folders].filter(([id]) => id !== ruleId));
  }

  function show(node: number) {
    results.focus(node);
    results.select(node);
  }
</script>

<section class="verdicts" aria-label={t('verdicts.heading')}>
  {#if error}
    <ErrorBanner {error} ondismiss={() => (error = null)} />
  {/if}
  {#if summary === null}
    {#if !error}<p class="muted">{t('verdicts.loading')}</p>{/if}
  {:else}
    {#if summary.folderOnly}
      <p class="muted">{t('verdicts.folderOnly')}</p>
    {/if}
    {#if summary.discoveryWarnings.length > 0}
      <p class="warning" role="status">{t('verdicts.warnings')}</p>
    {/if}
    <ul class="cards">
      {#each CARDS as verdict (verdict)}
        {@const tally = totalOf(verdict)}
        {#if tally}
          <li class="card v-{verdict}">
            <span class="label">{t(`verdict.${verdict}` as MessageKey)}</span>
            <span class="size">{fmt.bytes(size(tally))}</span>
            <span class="files">{t('verdicts.fileCount', { count: tally.files })}</span>
            {#if verdict === 'review' && summary.reviewCondition.files > 0}
              <span class="note">
                {t('verdicts.reviewCondition', { size: fmt.bytes(size(summary.reviewCondition)) })}
              </span>
            {/if}
          </li>
        {/if}
      {/each}
    </ul>

    <details>
      <summary>{t('verdicts.keep.heading')}</summary>
      <dl>
        {#each KEEP_KINDS as kind (kind)}
          {@const tally = summary.keep[kind]}
          {#if tally.files > 0}
            <dt>{t(`verdicts.keep.${kind}` as MessageKey)}</dt>
            <dd>
              {fmt.bytes(size(tally))} · {t('verdicts.fileCount', { count: tally.files })}
            </dd>
          {/if}
        {/each}
      </dl>
    </details>

    {#if summary.syncRoots.length > 0}
      <h4>{t('verdicts.syncRoots.heading')}</h4>
      <ul class="list">
        {#each summary.syncRoots as root (root.path + root.provider)}
          <li>
            <span class="strong">{root.name}</span>
            <span class="muted path" title={root.path}>{root.path}</span>
            <span class="muted">
              {root.registered
                ? t('verdicts.syncRoots.registered')
                : t('verdicts.syncRoots.unregistered')}
            </span>
            {#if root.foundInScan}
              <span class="num">{fmt.bytes(size(root.tally))}</span>
            {:else}
              <span class="muted">{t('verdicts.syncRoots.notInScan')}</span>
            {/if}
          </li>
        {/each}
      </ul>
    {/if}

    <h4>{t('verdicts.rules.heading')}</h4>
    {#if summary.disabledRules > 0}
      <p class="muted">{t('verdicts.disabledRules', { count: summary.disabledRules })}</p>
    {/if}
    {#if groups.length === 0}
      <p class="muted">{t('verdicts.rules.empty')}</p>
    {:else}
      <ul class="list rules">
        {#each groups as g (g.ruleId)}
          {@const loaded = folders.get(g.ruleId)}
          <li>
            <div class="rule">
              {#if g.verdict === 'safeToDelete' && results.scanId !== null}
                {@const scanId = results.scanId}
                <input
                  type="checkbox"
                  aria-label={t('actions.pickRule', { rule: description(g) })}
                  title={t('actions.pickRule', { rule: description(g) })}
                  checked={selection.hasRule(g.ruleId, scanId)}
                  onchange={() => selection.toggleRule(g.ruleId, scanId)}
                />
              {/if}
              <span class="badge v-{g.verdict}">{t(`verdict.${g.verdict}` as MessageKey)}</span>
              <span class="strong desc" title={g.ruleId}>{description(g)}</span>
              <span class="muted">{t(`verdicts.risk.${g.risk}` as MessageKey)}</span>
              <span class="muted">{t('verdicts.fileCount', { count: g.tally.files })}</span>
              <span class="num">{fmt.bytes(size(g.tally))}</span>
              <button
                type="button"
                class="link"
                aria-expanded={loaded !== undefined}
                onclick={() => (loaded ? hideFolders(g.ruleId) : loadFolders(g.ruleId))}
              >
                {loaded
                  ? t('verdicts.rules.hideFolders')
                  : `${t('verdicts.rules.showFolders')} (${t('verdicts.rules.folderCount', { count: g.folderCount })})`}
              </button>
            </div>
            {#if loaded}
              <ul class="folders">
                {#each loaded.items as f (f.node)}
                  <li>
                    {#if results.scanId !== null}
                      {@const scanId = results.scanId}
                      <input
                        type="checkbox"
                        aria-label={t('actions.pick', { name: f.path })}
                        checked={selection.hasNode(f.node, scanId)}
                        onchange={() => selection.toggleNode(f.node, scanId)}
                      />
                    {/if}
                    <button
                      type="button"
                      class="link path"
                      title={f.path}
                      onclick={() => show(f.node)}
                    >
                      {f.path}
                    </button>
                    <span class="num">{fmt.bytes(size(f.tally))}</span>
                  </li>
                {/each}
                {#if loaded.items.length < loaded.total}
                  <li>
                    <button type="button" class="link" onclick={() => loadFolders(g.ruleId)}>
                      {t('verdicts.rules.more')}
                    </button>
                  </li>
                {/if}
              </ul>
            {/if}
          </li>
        {/each}
      </ul>
    {/if}
  {/if}
</section>

<style>
  .verdicts {
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
    padding: 0.5rem;
  }
  .cards {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(11rem, 1fr));
    gap: 0.5rem;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .card {
    display: flex;
    flex-direction: column;
    gap: 0.15rem;
    padding: 0.5rem 0.75rem;
    background: var(--surface);
    border: 1px solid var(--border);
    border-left: 4px solid var(--verdict-color, var(--border));
    border-radius: var(--radius);
  }
  .card .size {
    font-size: 1.3rem;
    font-weight: 600;
    font-variant-numeric: tabular-nums;
  }
  .label,
  .strong {
    font-weight: 600;
  }
  .files,
  .note,
  .muted {
    opacity: 0.75;
    font-size: 0.85rem;
  }
  .warning {
    margin: 0;
    padding: 0.4rem 0.6rem;
    border: 1px solid var(--border);
    border-left: 4px solid var(--accent);
    border-radius: var(--radius);
  }
  h4 {
    margin: 0.5rem 0 0;
  }
  dl {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 0.2rem 1rem;
    margin: 0.4rem 0 0;
  }
  dd {
    margin: 0;
    font-variant-numeric: tabular-nums;
  }
  .list {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .list > li {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 0.3rem 0.75rem;
    padding: 0.25rem 0;
    border-bottom: 1px solid var(--border);
  }
  .rules > li {
    flex-direction: column;
    align-items: stretch;
  }
  .rule {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 0.3rem 0.75rem;
  }
  .desc {
    flex: 1;
    min-width: 12rem;
  }
  .num {
    font-variant-numeric: tabular-nums;
  }
  .path {
    max-width: 40rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .folders {
    margin: 0.25rem 0 0 1rem;
    padding: 0;
    list-style: none;
  }
  .folders li {
    display: flex;
    gap: 0.75rem;
    align-items: baseline;
  }
  .link {
    padding: 0;
    border: 0;
    background: none;
    color: var(--accent);
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  .badge {
    font-size: 0.75rem;
    padding: 0 0.35rem;
    border: 1px solid var(--verdict-color, var(--border));
    border-radius: var(--radius);
  }
  .v-onlineOnlyCandidate {
    --verdict-color: #3b82f6;
  }
  .v-safeToDelete {
    --verdict-color: #16a34a;
  }
  .v-review {
    --verdict-color: #d97706;
  }
  .v-keep {
    --verdict-color: #6b7280;
  }
</style>
