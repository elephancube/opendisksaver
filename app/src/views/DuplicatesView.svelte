<script lang="ts">
  import { SvelteMap, SvelteSet } from 'svelte/reactivity';
  import ActionPreview from '../components/ActionPreview.svelte';
  import DuplicateGroupDetails from '../components/DuplicateGroupDetails.svelte';
  import ErrorBanner from '../components/ErrorBanner.svelte';
  import HardlinkPreview from '../components/HardlinkPreview.svelte';
  import {
    api,
    type DuplicateGroupRow,
    type ExecutionSummary,
    type GroupPick,
    type KeepPlan,
    type KeepPolicy,
  } from '../lib/api';
  import {
    GROUP_PAGE,
    POLICIES,
    keepRequest,
    picksFromPlan,
    planUsable,
    policyHint,
    policyMessage,
    share,
    stageFraction,
    stageMessage,
  } from '../lib/duplicates';
  import { fmt, t } from '../lib/i18n/index.svelte';
  import { duplicates } from '../lib/stores/duplicates.svelte';
  import { results } from '../lib/stores/results.svelte';
  import { settings } from '../lib/stores/settings.svelte';
  import { view } from '../lib/stores/view.svelte';

  const scanId = $derived(results.scanId);
  let policy = $state<KeepPolicy>('oldest');
  /** Manual picks: group index -> node to keep. They override the policy for their group. */
  const manual = new SvelteMap<number, number>();
  /** Bumped to compute the plan again (an action changed what is left). */
  let replan = $state(0);
  let plan = $state.raw<KeepPlan | null>(null);
  let planError = $state<unknown>(null);
  let groups = $state.raw<DuplicateGroupRow[]>([]);
  let groupsTotal = $state(0);
  let listError = $state<unknown>(null);
  const open = new SvelteSet<number>();
  let showExcluded = $state(false);
  let recycleOpen = $state(false);
  let hardlinkPicks = $state.raw<GroupPick[] | null>(null);
  /** An action ran since the detection: the lists show the state at detection time. */
  let changed = $state(false);
  let generation = 0;

  const phase = $derived(duplicates.phase);
  const summary = $derived(duplicates.summary);
  const usable = $derived(planUsable(plan));
  const manualWithoutPicks = $derived(policy === 'manual' && manual.size === 0);

  // A different scan invalidates the detection.
  $effect(() => {
    duplicates.syncWith(scanId);
  });

  // The list and the plan follow the detection result.
  $effect(() => {
    const id = scanId;
    void duplicates.version;
    if (id === null || duplicates.phase !== 'done') {
      groups = [];
      groupsTotal = 0;
      plan = null;
      return;
    }
    changed = false;
    manual.clear();
    open.clear();
    void loadGroups(id, true);
  });

  // The plan follows the policy and the manual picks.
  $effect(() => {
    const id = scanId;
    const request = keepRequest(policy, manual);
    void duplicates.version;
    void replan;
    if (id === null || duplicates.phase !== 'done') return;
    const gen = ++generation;
    api.duplicatesPlan(id, request).then(
      (p) => {
        if (gen !== generation) return;
        plan = p;
        planError = null;
      },
      (e: unknown) => {
        if (gen === generation) {
          plan = null;
          planError = e;
        }
      },
    );
  });

  async function loadGroups(id: number, reset: boolean) {
    try {
      const page = await api.duplicatesGroups(id, reset ? 0 : groups.length, GROUP_PAGE);
      groups = reset ? page.items : [...groups, ...page.items];
      groupsTotal = page.total;
      listError = null;
    } catch (e) {
      listError = e;
    }
  }

  function toggle(index: number) {
    if (!open.delete(index)) open.add(index);
  }

  function pick(group: number, node: number) {
    manual.set(group, node);
  }

  function clearPick(group: number) {
    manual.delete(group);
  }

  /** The batch the user sees in the plan: what the preview dialogs send. */
  function currentPicks(): GroupPick[] {
    return plan ? picksFromPlan(plan) : [];
  }

  /** Frozen when the dialog opens, so a plan change underneath cannot alter what was shown. */
  let recyclePicks = $state.raw<GroupPick[]>([]);
  function openRecycle() {
    recyclePicks = currentPicks();
    recycleOpen = true;
  }

  function openHardlink() {
    hardlinkPicks = currentPicks();
  }

  /** After a real run the lists still show the detection; the plan skips what was removed. */
  function afterAction(outcome: ExecutionSummary) {
    if (outcome.dryRun) return;
    changed = true;
    replan++;
  }

  const progress = $derived(duplicates.progress);
  const minSize = $derived(settings.value?.duplicate_min_size_bytes ?? 1024 * 1024);
</script>

<section class="duplicates">
  <div class="top">
    <h2>{t('duplicates.heading')}</h2>
    <button type="button" onclick={() => view.show('results')}>{t('duplicates.back')}</button>
  </div>

  {#if scanId === null}
    <p class="empty">{t('results.empty')}</p>
  {:else}
    <p class="muted">{t('duplicates.intro', { size: fmt.bytes(minSize) })}</p>

    {#if duplicates.error}
      <ErrorBanner error={duplicates.error} ondismiss={() => duplicates.dismissError()} />
    {/if}

    {#if phase === 'idle' || phase === 'cancelled' || phase === 'failed'}
      {#if phase === 'cancelled'}
        <p class="notice" role="status">{t('duplicates.cancelled')}</p>
      {/if}
      <div>
        <button type="button" class="primary" onclick={() => void duplicates.start(scanId)}>
          {phase === 'idle' ? t('duplicates.start') : t('duplicates.startAgain')}
        </button>
      </div>
    {:else if phase === 'running'}
      <section class="progress" aria-live="polite">
        {#if progress}
          {@const m = stageMessage(progress.stage)}
          <p class="strong">{t(m.key)}</p>
          <progress max="1" value={stageFraction(progress)}></progress>
          <p class="muted">
            {t('duplicates.progress.files', {
              done: fmt.number(progress.filesDone),
              total: fmt.number(progress.filesTotal),
            })}
            {#if progress.bytesTotal > 0}
              ·
              {t('duplicates.progress.bytes', {
                done: fmt.bytes(progress.bytesDone),
                total: fmt.bytes(progress.bytesTotal),
              })}
            {/if}
          </p>
        {:else}
          <p>{t('duplicates.progress.starting')}</p>
        {/if}
        <p class="muted">{t('duplicates.progress.safe')}</p>
        <div>
          <button type="button" onclick={() => void duplicates.cancel()}>
            {t('duplicates.cancel')}
          </button>
        </div>
      </section>
    {:else if phase === 'done' && summary}
      <div class="hero">
        <button type="button" class="again" onclick={() => void duplicates.start(scanId)}>
          {t('duplicates.startAgain')}
        </button>
        <span class="hero-label">{t('duplicates.hero.label')}</span>
        <span class="hero-number">{fmt.bytes(summary.reclaimable)}</span>
        <span class="muted">
          {t('duplicates.hero.note', {
            groups: fmt.number(summary.groups),
            files: fmt.number(summary.files),
          })}
        </span>
      </div>
      {#if summary.excluded.length > 0 || summary.changed > 0 || summary.readFailed > 0}
        <button
          type="button"
          class="link"
          aria-expanded={showExcluded}
          onclick={() => (showExcluded = !showExcluded)}
        >
          {t('duplicates.excluded.toggle')}
        </button>
        {#if showExcluded}
          <ul class="plain">
            {#each summary.excluded as x (x.reason)}
              <li>
                {t(`duplicates.excluded.${x.reason}`)}: {fmt.number(x.files)}
                ({fmt.bytes(x.bytes)})
              </li>
            {/each}
            {#if summary.changed > 0}
              <li>{t('duplicates.excluded.changed')}: {fmt.number(summary.changed)}</li>
            {/if}
            {#if summary.readFailed > 0}
              <li>{t('duplicates.excluded.readFailed')}: {fmt.number(summary.readFailed)}</li>
            {/if}
            {#if summary.cloudAtRead > 0}
              <li>{t('duplicates.excluded.cloudAtRead')}: {fmt.number(summary.cloudAtRead)}</li>
            {/if}
          </ul>
        {/if}
      {/if}

      {#if changed}
        <p class="notice warn" role="status">{t('duplicates.changedNotice')}</p>
      {/if}

      <section class="policy" aria-labelledby="policy-title">
        <h3 id="policy-title">{t('duplicates.policy.heading')}</h3>
        <div class="radios" role="radiogroup" aria-labelledby="policy-title">
          {#each POLICIES as p (p)}
            {@const m = policyMessage(p)}
            <label>
              <input type="radio" name="policy" value={p} bind:group={policy} />
              {t(m.key)}
            </label>
          {/each}
        </div>
        <p class="muted">{t(policyHint(policy).key)}</p>
        {#if manualWithoutPicks}
          <p class="notice" role="status">{t('duplicates.manualNeedsPicks')}</p>
        {/if}
        {#if planError}
          <ErrorBanner error={planError} ondismiss={() => (planError = null)} />
        {/if}
        {#if plan}
          <p class="plan" role="status">
            {t('duplicates.plan.summary', {
              groups: fmt.number(plan.summary.groups),
              files: fmt.number(plan.summary.files),
              recycle: fmt.bytes(plan.summary.freedRecycle),
              hardlink: fmt.bytes(plan.summary.freedHardlink),
            })}
            {#if plan.summary.skipped > 0}
              <span class="muted">
                {t('duplicates.plan.skipped', { count: fmt.number(plan.summary.skipped) })}
              </span>
            {/if}
          </p>
          <p class="muted">{t('duplicates.plan.keepNote')}</p>
        {/if}
        <div class="actions">
          <button type="button" class="primary" disabled={!usable} onclick={openRecycle}>
            {t('duplicates.action.recycle')}
          </button>
          <button type="button" disabled={!usable} onclick={openHardlink}>
            {t('duplicates.action.hardlink')}
          </button>
        </div>
        <p class="muted">{t('duplicates.action.note')}</p>
      </section>

      <section aria-labelledby="groups-title">
        <h3 id="groups-title">
          {t('duplicates.groups.heading', { count: fmt.number(groupsTotal) })}
        </h3>
        {#if listError}
          <ErrorBanner error={listError} ondismiss={() => (listError = null)} />
        {/if}
        {#if groups.length === 0 && !listError}
          <p class="muted">{t('duplicates.groups.none')}</p>
        {/if}
        <ul class="groups">
          {#each groups as g (g.index)}
            {@const isOpen = open.has(g.index)}
            <li>
              <button
                type="button"
                class="group-head"
                aria-expanded={isOpen}
                onclick={() => toggle(g.index)}
              >
                <span aria-hidden="true">{isOpen ? '▾' : '▸'}</span>
                <span class="path" title={g.firstPath}>{g.firstPath}</span>
                <span class="num">{t('duplicates.copies', { count: g.copies })}</span>
                <span class="num">{fmt.bytes(g.size)}</span>
                <span class="num strong">{fmt.bytes(g.reclaimable)}</span>
                <span
                  class="bar"
                  aria-hidden="true"
                  style:--w="{share(g.reclaimable, summary.reclaimable) * 100}%"
                ></span>
              </button>
              {#if isOpen && scanId !== null}
                <DuplicateGroupDetails
                  {scanId}
                  group={g.index}
                  {plan}
                  picked={manual.has(g.index)}
                  version={duplicates.version}
                  onpick={(node) => pick(g.index, node)}
                  onclear={() => clearPick(g.index)}
                />
              {/if}
            </li>
          {/each}
        </ul>
        {#if groups.length < groupsTotal && scanId !== null}
          <button type="button" onclick={() => void loadGroups(scanId, false)}>
            {t('actions.showMore', { count: fmt.number(groupsTotal - groups.length) })}
          </button>
        {/if}
      </section>
    {/if}
  {/if}
</section>

{#if recycleOpen}
  <ActionPreview
    load={(id) => api.duplicatesRecyclePreview(id, recyclePicks)}
    onfinished={afterAction}
    onclose={() => (recycleOpen = false)}
  />
{/if}
{#if hardlinkPicks !== null}
  <HardlinkPreview
    picks={hardlinkPicks}
    onfinished={afterAction}
    onclose={() => (hardlinkPicks = null)}
  />
{/if}

<style>
  .duplicates {
    max-width: 70rem;
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
  }
  .top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 1rem;
  }
  h2,
  h3 {
    margin: 0;
  }
  h3 {
    font-size: 1rem;
  }
  section {
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
  }
  .muted {
    margin: 0;
    opacity: 0.75;
    font-size: 0.85rem;
  }
  .strong {
    font-weight: 600;
  }
  .notice {
    margin: 0;
    padding: 0.4rem 0.6rem;
    border-left: 4px solid var(--accent);
    background: var(--surface);
  }
  .notice.warn {
    border-left-color: #d97706;
  }
  .hero {
    position: relative;
    display: flex;
    flex-direction: column;
    padding: 0.5rem 0.9rem;
    background: var(--surface);
    border: 1px solid var(--border);
    border-left: 4px solid #16a34a;
    border-radius: var(--radius);
  }
  .again {
    position: absolute;
    top: 0.6rem;
    right: 0.75rem;
  }
  .hero-label {
    padding-right: 9rem;
    font-weight: 600;
  }
  .hero-number {
    font-size: 2rem;
    font-weight: 700;
    font-variant-numeric: tabular-nums;
  }
  .policy {
    padding: 0.6rem 0.75rem;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--surface);
  }
  .radios {
    display: flex;
    flex-wrap: wrap;
    gap: 0.5rem 1.25rem;
  }
  .plan {
    margin: 0;
    font-weight: 600;
  }
  .actions {
    display: flex;
    gap: 0.5rem;
    flex-wrap: wrap;
  }
  .plain {
    margin: 0;
    padding-left: 1.25rem;
  }
  progress {
    width: 100%;
  }
  .groups {
    margin: 0;
    padding: 0;
    list-style: none;
    border: 1px solid var(--border);
    border-radius: var(--radius);
  }
  .groups li + li {
    border-top: 1px solid var(--border);
  }
  .group-head {
    position: relative;
    display: flex;
    align-items: baseline;
    gap: 0.75rem;
    width: 100%;
    padding: 0.35rem 0.6rem;
    font: inherit;
    color: inherit;
    text-align: left;
    background: transparent;
    border: 0;
    cursor: pointer;
  }
  .group-head .path {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .num {
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .bar {
    position: absolute;
    left: 0;
    bottom: 0;
    height: 2px;
    width: var(--w);
    background: #16a34a;
  }
  .link {
    align-self: flex-start;
    padding: 0;
    border: 0;
    background: none;
    color: var(--accent);
    font: inherit;
    cursor: pointer;
  }
  button:not(.group-head):not(.link) {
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
  .empty {
    opacity: 0.8;
  }
</style>
