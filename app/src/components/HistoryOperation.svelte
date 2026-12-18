<script lang="ts">
  import { historyMenu } from '../lib/itemMenu';
  import {
    api,
    type HardlinkUndoReport,
    type HistoryItemRow,
    type OperationSummary,
    type RepinReport,
    type RestoreReport,
  } from '../lib/api';
  import ErrorBanner from './ErrorBanner.svelte';
  import {
    ITEM_PAGE,
    actionKey,
    canHardlinkUndo,
    canUndo,
    endKey,
    hardlinkUndoStatusMessage,
    hardlinkUndoTally,
    outcomeCounts,
    permanentInMixed,
    outcomeKey,
    reasonMessage,
    restoreStatusMessage,
    restoreTally,
  } from '../lib/history';
  import { fmt, t } from '../lib/i18n/index.svelte';
  import { canRepin, followUpStatusMessage, repinStatusMessage, repinTally } from '../lib/online';

  let { op, onchanged }: { op: OperationSummary; onchanged: () => void } = $props();

  let expanded = $state(false);
  let rows = $state<HistoryItemRow[]>([]);
  let rowsTotal = $state(0);
  let loading = $state(false);
  let busy = $state(false);
  let error = $state<unknown>(null);
  let report = $state<RestoreReport | null>(null);
  let exported = $state<string | null>(null);
  let repinReport = $state<RepinReport | null>(null);
  let hardlinkReport = $state<HardlinkUndoReport | null>(null);
  /** "Pin again" waiting for confirmation: item ids (`null`: all) and whether it downloads. */
  let confirmRepin = $state<{ ids: number[] | null; downloads: boolean } | null>(null);

  const undoable = $derived(canUndo(op));
  const counts = $derived(outcomeCounts(op));
  const permanent = $derived(permanentInMixed(op));
  const tally = $derived(report ? restoreTally(report) : null);
  const hardlinkUndoable = $derived(canHardlinkUndo(op));
  const hardlinkTally = $derived(hardlinkReport ? hardlinkUndoTally(hardlinkReport) : null);
  const repinnable = $derived(canRepin(op));
  const repinDone = $derived(repinReport ? repinTally(repinReport) : null);

  /** Runs "pin again" after the confirmation, which covered downloads if `downloads`. */
  async function repin(itemIds: number[] | null, downloads: boolean) {
    confirmRepin = null;
    busy = true;
    error = null;
    try {
      repinReport = await api.historyRepin(op.id, itemIds, downloads);
      if (expanded) await loadItems(true);
      onchanged();
    } catch (e) {
      error = e;
    } finally {
      busy = false;
    }
  }

  async function loadItems(reset: boolean) {
    loading = true;
    error = null;
    try {
      const offset = reset ? 0 : rows.length;
      const limit = reset ? Math.max(ITEM_PAGE, rows.length) : ITEM_PAGE;
      const page = await api.historyItems(op.id, offset, limit);
      rows = reset ? page.items : [...rows, ...page.items];
      rowsTotal = page.total;
    } catch (e) {
      error = e;
    } finally {
      loading = false;
    }
  }

  function toggle() {
    expanded = !expanded;
    if (expanded) void loadItems(true);
  }

  async function undo(itemIds: number[] | null) {
    busy = true;
    error = null;
    try {
      report = await api.historyRestore(op.id, itemIds);
      if (expanded) await loadItems(true);
      onchanged();
    } catch (e) {
      error = e;
    } finally {
      busy = false;
    }
  }

  /** Turns replaced files back into independent files (the original comes from the bin). */
  async function hardlinkUndo(itemIds: number[] | null) {
    busy = true;
    error = null;
    try {
      hardlinkReport = await api.historyHardlinkUndo(op.id, itemIds);
      if (expanded) await loadItems(true);
      onchanged();
    } catch (e) {
      error = e;
    } finally {
      busy = false;
    }
  }

  async function exportCsv() {
    error = null;
    exported = null;
    try {
      exported = await api.historyExportCsv(op.id);
    } catch (e) {
      error = e;
    }
  }
</script>

<li class="op" class:dry={op.dryRun}>
  <div class="head">
    <div class="title">
      <strong>{t(actionKey(op.kind))}</strong>
      {#if op.dryRun}
        <span class="badge dry-badge">{t('history.dryRun')}</span>
      {/if}
      <span class="badge" class:warn={op.endStatus !== 'completed'}>{t(endKey(op))}</span>
      <time datetime={new Date(op.started).toISOString()}>{fmt.date(op.started)}</time>
    </div>
    <div class="actions">
      {#if undoable}
        <button type="button" class="primary" disabled={busy} onclick={() => void undo(null)}>
          {busy ? t('history.undoing') : t('history.undoAll', { count: op.restorable })}
        </button>
      {/if}
      {#if hardlinkUndoable}
        <button
          type="button"
          class="primary"
          disabled={busy}
          onclick={() => void hardlinkUndo(null)}
        >
          {busy
            ? t('history.undoing')
            : t('history.hardlinkUndoAll', { count: op.hardlinkUndoable })}
        </button>
      {/if}
      {#if repinnable}
        <button
          type="button"
          disabled={busy}
          onclick={() => (confirmRepin = { ids: null, downloads: op.repinDownloads.count > 0 })}
        >
          {t('history.repinAll', { count: op.repinnable })}
        </button>
      {/if}
      <button type="button" onclick={toggle} aria-expanded={expanded}>
        {t(expanded ? 'history.hideItems' : 'history.showItems')}
      </button>
      <button type="button" onclick={() => void exportCsv()}>{t('history.export')}</button>
    </div>
  </div>

  <p class="counts">
    <span>{t('history.items', { count: op.total.count })} · {fmt.bytes(op.total.bytes)}</span>
    {#each counts as c (c.kind)}
      <span class="count {c.kind}">
        {t(`history.count.${c.kind}`, { count: c.count, size: fmt.bytes(c.bytes) })}
      </span>
    {/each}
    {#if permanent}
      <span class="count failed">
        {t('history.count.deletedPermanently', {
          count: permanent.count,
          size: fmt.bytes(permanent.bytes),
        })}
      </span>
    {/if}
    {#if op.restorable > 0 && !op.dryRun}
      <span class="count">{t('history.count.restorable', { count: op.restorable })}</span>
    {/if}
    {#if op.followUp}
      <span class="count">
        {t('history.count.followUp', {
          freed: op.followUp.freed.count,
          pending: op.followUp.pending.count,
          failed: op.followUp.failed.count,
        })}
      </span>
    {/if}
  </p>
  {#if confirmRepin}
    <div class="confirm" role="alertdialog" aria-label={t('history.repin.confirmTitle')}>
      <p>{t('history.repin.confirm')}</p>
      {#if confirmRepin.downloads}
        <p class="problem">
          {confirmRepin.ids
            ? t('history.repin.downloadsOne')
            : t('history.repin.downloads', {
                count: op.repinDownloads.count,
                size: fmt.bytes(op.repinDownloads.bytes),
              })}
        </p>
      {/if}
      <div class="actions">
        <button type="button" onclick={() => (confirmRepin = null)}>
          {t('history.repin.cancel')}
        </button>
        <button
          type="button"
          class="primary"
          disabled={busy}
          onclick={() => void repin(confirmRepin?.ids ?? null, confirmRepin?.downloads ?? false)}
        >
          {t('history.repin.go')}
        </button>
      </div>
    </div>
  {/if}
  {#if op.deletedNotRecycled.count > 0}
    <p class="problem" role="note">
      {t('history.deletedNotRecycled', { count: op.deletedNotRecycled.count })}
    </p>
  {/if}
  {#if op.dryRun}
    <p class="dry-note">{t('history.dryRunNote')}</p>
  {/if}

  {#if error}
    <ErrorBanner {error} ondismiss={() => (error = null)} />
  {/if}
  {#if exported}
    <p class="status" role="status">{t('history.exported', { path: exported })}</p>
  {/if}

  {#if repinReport && repinDone}
    <section class="report" aria-label={t('history.repin.heading')}>
      <div class="report-head">
        <strong>{t('history.repin.heading')}</strong>
        <button type="button" onclick={() => (repinReport = null)}>
          {t('history.restore.close')}
        </button>
      </div>
      {#if repinReport.dryRun}
        <p class="dry-note">{t('history.repin.dryRun')}</p>
      {:else}
        <p>{t('history.repin.summary', { done: repinDone.done, total: repinDone.total })}</p>
      {/if}
      {#if repinReport.journalError}
        <p class="problem" role="alert">{t('history.restore.journalError')}</p>
      {/if}
      <ul class="results">
        {#each repinReport.items as r (r.index)}
          {@const m = repinStatusMessage(r.status)}
          <li class:problem={r.status.kind !== 'repinned' && r.status.kind !== 'simulated'}>
            <span class="path">{r.path}</span>
            <span>{t(m.key, m.params)}</span>
          </li>
        {/each}
      </ul>
    </section>
  {/if}

  {#if hardlinkReport && hardlinkTally}
    <section class="report" aria-label={t('history.hardlinkUndo.heading')}>
      <div class="report-head">
        <strong>{t('history.hardlinkUndo.heading')}</strong>
        <button type="button" onclick={() => (hardlinkReport = null)}>
          {t('history.restore.close')}
        </button>
      </div>
      {#if hardlinkReport.dryRun}
        <p class="dry-note">{t('history.hardlinkUndo.dryRun')}</p>
      {:else}
        <p>
          {t('history.hardlinkUndo.summary', {
            done: hardlinkTally.undone,
            total: hardlinkTally.total,
          })}
        </p>
      {/if}
      {#if hardlinkReport.journalError}
        <p class="problem" role="alert">{t('history.restore.journalError')}</p>
      {/if}
      <ul class="results">
        {#each hardlinkReport.items as r (r.index)}
          {@const m = hardlinkUndoStatusMessage(r.status)}
          <li class:problem={r.status.kind !== 'undone' && r.status.kind !== 'simulated'}>
            <span class="path">{r.path}</span>
            <span>{t(m.key, m.params)}</span>
          </li>
        {/each}
      </ul>
    </section>
  {/if}

  {#if report && tally}
    <section class="report" aria-label={t('history.restore.heading')}>
      <div class="report-head">
        <strong>{t('history.restore.heading')}</strong>
        <button type="button" onclick={() => (report = null)}>{t('history.restore.close')}</button>
      </div>
      {#if report.dryRun}
        <p class="dry-note">{t('history.restore.dryRun')}</p>
      {:else}
        <p>{t('history.restore.summary', { restored: tally.restored, total: tally.total })}</p>
      {/if}
      {#if report.journalError}
        <p class="problem" role="alert">{t('history.restore.journalError')}</p>
      {/if}
      <ul class="results">
        {#each report.items as r (r.index)}
          {@const m = restoreStatusMessage(r.status)}
          <li class:problem={r.status.kind !== 'restored' && r.status.kind !== 'simulated'}>
            <span class="path">{r.path}</span>
            <span>{t(m.key, m.params)}</span>
          </li>
        {/each}
      </ul>
    </section>
  {/if}

  {#if expanded}
    <table>
      <thead>
        <tr>
          <th scope="col">{t('history.col.path')}</th>
          <th scope="col" class="num">{t('history.col.size')}</th>
          <th scope="col">{t('history.col.result')}</th>
          <th scope="col"><span class="visually-hidden">{t('history.undoItem')}</span></th>
        </tr>
      </thead>
      <tbody>
        {#each rows as row (row.index)}
          {@const reason = reasonMessage(row.outcome)}
          <tr use:historyMenu={{ opId: op.id, index: row.index }}>
            <td class="path">
              {#if row.action !== op.kind}
                <span class="badge">{t(actionKey(row.action))}</span>
              {/if}
              {row.path}
            </td>
            <td class="num">{fmt.bytes(row.size)}</td>
            <td>
              {t(outcomeKey(row.outcome))}
              {#if reason}
                <br /><small>{t(reason.key, reason.params)}</small>
              {/if}
              {#if row.followUp}
                {@const f = followUpStatusMessage(row.followUp)}
                <br /><small>{t(f.key, f.params)}</small>
              {/if}
              {#if row.hardlinkTemp}
                <br /><small>{t('hardlink.recovery.tempPath', { path: row.hardlinkTemp })}</small>
              {/if}
            </td>
            <td>
              {#if row.restorable && !op.dryRun}
                <button type="button" disabled={busy} onclick={() => void undo([row.index])}>
                  {t('history.undoItem')}
                </button>
              {:else if row.repinnable && !op.dryRun}
                <button
                  type="button"
                  disabled={busy}
                  onclick={() =>
                    (confirmRepin = { ids: [row.index], downloads: row.previousPin === 'pinned' })}
                >
                  {t('history.repinItem')}
                </button>
              {:else if row.hardlinkUndoable && !op.dryRun}
                <button
                  type="button"
                  disabled={busy}
                  onclick={() => void hardlinkUndo([row.index])}
                >
                  {t('history.hardlinkUndoItem')}
                </button>
              {:else if row.undoUnsupported}
                <small>{t('history.undoUnsupported')}</small>
              {/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
    {#if loading}
      <p>{t('tree.loading')}</p>
    {:else if rows.length < rowsTotal}
      <button type="button" onclick={() => void loadItems(false)}>
        {t('history.showMore', { count: rowsTotal - rows.length })}
      </button>
    {/if}
  {/if}
</li>

<style>
  .op {
    list-style: none;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--surface);
    padding: 0.75rem 1rem;
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
  }
  .op.dry {
    border-style: dashed;
  }
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 0.5rem;
  }
  .title {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.5rem;
  }
  time {
    opacity: 0.8;
  }
  .actions {
    display: flex;
    gap: 0.4rem;
  }
  .badge {
    font-size: 0.75rem;
    padding: 0.05rem 0.5rem;
    border: 1px solid var(--border);
    border-radius: 999px;
    background: var(--bg);
  }
  .badge.warn {
    border-color: var(--danger-fg, #c0392b);
  }
  .dry-badge {
    border-color: var(--accent);
  }
  .counts {
    margin: 0;
    display: flex;
    flex-wrap: wrap;
    gap: 0.25rem 1rem;
    font-size: 0.9rem;
  }
  .count.failed,
  .count.pending {
    color: var(--danger-fg, #c0392b);
  }
  .dry-note {
    margin: 0;
    padding: 0.3rem 0.6rem;
    border-left: 4px solid var(--accent);
    font-size: 0.9rem;
  }
  .status {
    margin: 0;
    font-size: 0.9rem;
    word-break: break-all;
  }
  .confirm {
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
    padding: 0.5rem 0.75rem;
    border: 1px solid var(--border);
    border-left: 4px solid #d97706;
    border-radius: var(--radius);
  }
  .confirm p {
    margin: 0;
  }
  .report {
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--bg);
    padding: 0.5rem 0.75rem;
  }
  .report p {
    margin: 0.3rem 0;
  }
  .report-head {
    display: flex;
    justify-content: space-between;
    align-items: center;
  }
  .results {
    margin: 0;
    padding: 0;
    list-style: none;
    max-height: 16rem;
    overflow: auto;
    font-size: 0.9rem;
  }
  .results li {
    display: flex;
    justify-content: space-between;
    gap: 1rem;
    padding: 0.15rem 0;
  }
  .problem {
    color: var(--danger-fg, #c0392b);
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
  }
  .path {
    word-break: break-all;
  }
  small {
    opacity: 0.8;
  }
  button {
    font: inherit;
    color: inherit;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 0.2rem 0.7rem;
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
