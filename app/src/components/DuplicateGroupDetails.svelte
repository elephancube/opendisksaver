<script lang="ts">
  import { itemMenu } from '../lib/itemMenu';
  import { api, type DuplicateFileRow, type KeepPlan } from '../lib/api';
  import { FILE_PAGE, fileHints, fileRole } from '../lib/duplicates';
  import { fmt, t } from '../lib/i18n/index.svelte';
  import ErrorBanner from './ErrorBanner.svelte';

  /**
   * The copies of one duplicate group: path, last modified, hints, and which one the plan
   * keeps. Choosing a radio button keeps that copy (a manual pick that overrides the policy).
   */
  let {
    scanId,
    group,
    plan,
    picked,
    version,
    onpick,
    onclear,
  }: {
    scanId: number;
    group: number;
    plan: KeepPlan | null;
    /** The user picked the kept file of this group by hand. */
    picked: boolean;
    /** Changes when the backend data changed and the files must be read again. */
    version: number;
    onpick: (node: number) => void;
    onclear: () => void;
  } = $props();

  let files = $state.raw<DuplicateFileRow[]>([]);
  let total = $state(0);
  let loading = $state(false);
  let error = $state<unknown>(null);
  let generation = 0;

  async function load(reset: boolean) {
    const gen = reset ? ++generation : generation;
    loading = true;
    try {
      const page = await api.duplicatesGroupFiles(
        scanId,
        group,
        reset ? 0 : files.length,
        FILE_PAGE,
      );
      if (gen !== generation) return;
      files = reset ? page.items : [...files, ...page.items];
      total = page.total;
    } catch (e) {
      if (gen === generation) error = e;
    } finally {
      if (gen === generation) loading = false;
    }
  }

  $effect(() => {
    void scanId;
    void group;
    void version;
    void load(true);
  });

  const skipped = $derived(plan?.skipped.find((s) => s.group === group) ?? null);
</script>

<div class="details">
  {#if error}
    <ErrorBanner {error} ondismiss={() => (error = null)} />
  {/if}
  <table>
    <thead>
      <tr>
        <th scope="col">{t('duplicates.col.keep')}</th>
        <th scope="col">{t('duplicates.col.path')}</th>
        <th scope="col" class="num">{t('duplicates.col.modified')}</th>
        <th scope="col" class="num">{t('duplicates.col.frees')}</th>
      </tr>
    </thead>
    <tbody>
      {#each files as f (f.node)}
        {@const role = fileRole(plan, group, f.node)}
        <tr
          class:keep={role === 'keep'}
          class:remove={role === 'remove'}
          use:itemMenu={{ scanId, node: f.node }}
        >
          <td>
            <input
              type="radio"
              name="keep-{group}"
              checked={role === 'keep'}
              aria-label={t('duplicates.keepThis')}
              onchange={() => onpick(f.node)}
            />
            {#if role === 'keep'}
              <span class="tag keep-tag">{t('duplicates.role.keep')}</span>
            {:else if role === 'remove'}
              <span class="tag">{t('duplicates.role.remove')}</span>
            {/if}
          </td>
          <td class="path">
            <span title={f.path}>{f.path}</span>
            {#each f.otherPaths as other (other)}
              <br /><small class="other" title={other}>{t('duplicates.otherName')} {other}</small>
            {/each}
            {#each fileHints(f) as h, i (i)}
              <br /><small class="hint">{t(h.key, h.params)}</small>
            {/each}
          </td>
          <td class="num">
            {f.modified === null ? t('duplicates.unknownDate') : fmt.date(f.modified)}
          </td>
          <td class="num">{fmt.bytes(f.freeable)}</td>
        </tr>
      {/each}
    </tbody>
  </table>
  {#if loading}
    <p class="muted">{t('tree.loading')}</p>
  {:else if files.length < total}
    <button type="button" onclick={() => void load(false)}>
      {t('actions.showMore', { count: fmt.number(total - files.length) })}
    </button>
  {/if}
  {#if skipped}
    <p class="muted">{t(`duplicates.skip.${skipped.reason}`)}</p>
  {/if}
  {#if picked}
    <button type="button" class="link" onclick={onclear}>{t('duplicates.usePolicy')}</button>
  {/if}
</div>

<style>
  .details {
    padding: 0.4rem 0.6rem 0.6rem;
    background: var(--bg);
    border-top: 1px solid var(--border);
  }
  table {
    width: 100%;
    border-collapse: collapse;
    font-size: 0.9rem;
  }
  th,
  td {
    text-align: left;
    padding: 0.25rem 0.4rem;
    border-bottom: 1px solid var(--border);
    vertical-align: top;
  }
  .num {
    text-align: right;
    white-space: nowrap;
    font-variant-numeric: tabular-nums;
  }
  .path {
    word-break: break-all;
  }
  tr.keep {
    background: color-mix(in srgb, #16a34a 12%, transparent);
  }
  tr.remove .path > span {
    text-decoration: line-through;
    text-decoration-color: var(--border);
  }
  .tag {
    margin-left: 0.3rem;
    font-size: 0.75rem;
    padding: 0.05rem 0.4rem;
    border: 1px solid var(--border);
    border-radius: 999px;
  }
  .keep-tag {
    border-color: #16a34a;
    font-weight: 600;
  }
  small {
    opacity: 0.8;
  }
  .hint {
    color: #b45309;
  }
  .muted {
    margin: 0.3rem 0 0;
    opacity: 0.75;
    font-size: 0.85rem;
  }
  .link {
    padding: 0;
    border: 0;
    background: none;
    color: var(--accent);
    font: inherit;
    cursor: pointer;
  }
</style>
