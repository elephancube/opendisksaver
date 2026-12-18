<script lang="ts">
  import { itemMenu } from '../lib/itemMenu';
  import { api, type RuleFolder, type RuleGroup } from '../lib/api';
  import type { SizeTally } from '../lib/bindings/SizeTally';
  import { fmt, locale, t, type MessageKey } from '../lib/i18n/index.svelte';
  import AskAiButton from './AskAiButton.svelte';
  import { results } from '../lib/stores/results.svelte';
  import { selection } from '../lib/stores/selection.svelte';

  /** Rule groups of one category; each expands into its folders (paged) with select boxes. */
  let { groups, onerror }: { groups: RuleGroup[]; onerror: (e: unknown) => void } = $props();

  /** Folders loaded per click in a rule group. */
  const FOLDER_PAGE = 20;

  /** Loaded folders per expanded rule id. */
  let folders = $state.raw<ReadonlyMap<string, { items: RuleFolder[]; total: number }>>(new Map());

  function size(tally: SizeTally): number {
    return results.sizeMode === 'logical' ? tally.logical : tally.allocated;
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
      onerror(e);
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

<ul class="rules">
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
        <span class="strong desc" title={g.ruleId}>{description(g)}</span>
        <span class="badge risk-{g.risk}">{t(`verdicts.risk.${g.risk}` as MessageKey)}</span>
        <span class="badge">
          {g.regenerable ? t('summary.regenerable') : t('summary.notRegenerable')}
        </span>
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
            <li use:itemMenu={{ scanId: results.scanId, node: f.node }}>
              {#if results.scanId !== null}
                {@const scanId = results.scanId}
                <input
                  type="checkbox"
                  aria-label={t('actions.pick', { name: f.path })}
                  checked={selection.hasNode(f.node, scanId)}
                  onchange={() => selection.toggleNode(f.node, scanId)}
                />
              {/if}
              <button type="button" class="link path" title={f.path} onclick={() => show(f.node)}>
                {f.path}
              </button>
              <span class="num">{fmt.bytes(size(f.tally))}</span>
              <AskAiButton
                item={{
                  path: f.path,
                  isDir: true,
                  sizeBytes: size(f.tally),
                  verdict: g.verdict,
                  reason: description(g),
                }}
              />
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

<style>
  .rules {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .rules > li {
    padding: 0.3rem 0;
    border-bottom: 1px solid var(--border);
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
  .strong {
    font-weight: 600;
  }
  .muted {
    opacity: 0.75;
    font-size: 0.85rem;
  }
  .num {
    font-variant-numeric: tabular-nums;
  }
  .badge {
    font-size: 0.75rem;
    padding: 0 0.35rem;
    border: 1px solid var(--border);
    border-radius: var(--radius);
  }
  .risk-low {
    border-color: #16a34a;
  }
  .risk-medium {
    border-color: #d97706;
  }
  .risk-high {
    border-color: var(--danger-fg);
    color: var(--danger-fg);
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
</style>
