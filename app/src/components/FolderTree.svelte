<script lang="ts">
  /* eslint-disable svelte/prefer-svelte-reactivity -- plain Map/Set held in $state.raw and replaced immutably */
  import { tick, untrack } from 'svelte';
  import { api, type NodeRow, type SizeMode } from '../lib/api';
  import { isBackendError } from '../lib/errors';
  import { fmt, t, type MessageKey } from '../lib/i18n/index.svelte';
  import { results } from '../lib/stores/results.svelte';
  import { selection } from '../lib/stores/selection.svelte';
  import { contextMenu } from '../lib/stores/contextMenu.svelte';
  import ErrorBanner from './ErrorBanner.svelte';
  import {
    flattenTree,
    nodeKey,
    scrollToReveal,
    visibleRange,
    type ChildPage,
    type FlatRow,
  } from '../lib/virtualList';

  const ROW_HEIGHT = 26;
  const PAGE_SIZE = 200;
  const ROOT = 0;

  let root = $state.raw<NodeRow | null>(null);
  let expanded = $state.raw<ReadonlySet<number>>(new Set([ROOT]));
  let pages = $state.raw<ReadonlyMap<number, ChildPage<NodeRow>>>(new Map());
  let loading = $state.raw<ReadonlySet<number>>(new Set());
  let error = $state.raw<unknown>(null);
  let cursorKey = $state<string>(nodeKey(ROOT));

  let scrollTop = $state(0);
  let viewportHeight = $state(0);
  let viewport: HTMLDivElement | undefined = $state();

  /** Incremented whenever in-flight responses must be discarded (new scan, size mode). */
  let generation = 0;
  let loadedScan: number | null = null;

  const flat = $derived(root ? flattenTree(root, expanded, pages) : []);
  const range = $derived(visibleRange(scrollTop, viewportHeight, ROW_HEIGHT, flat.length, 8));
  const visible = $derived(flat.slice(range.start, range.end));
  const cursorIndex = $derived(Math.max(0, indexOfKey(flat, cursorKey)));

  function indexOfKey(rows: FlatRow<NodeRow>[], key: string): number {
    for (let i = 0; i < rows.length; i++) if (rows[i]!.key === key) return i;
    return -1;
  }

  function fail(e: unknown) {
    if (isBackendError(e) && e.code === 'scan.stale') {
      results.clear();
      return;
    }
    error = e;
  }

  function sizeOf(row: NodeRow, mode: SizeMode): number {
    return mode === 'logical' ? row.logical : row.allocated;
  }

  function withPage(id: number, page: ChildPage<NodeRow>) {
    const next = new Map(pages);
    next.set(id, page);
    pages = next;
  }

  function setLoading(id: number, on: boolean) {
    const next = new Set(loading);
    if (on) next.add(id);
    else next.delete(id);
    loading = next;
  }

  /** Fetches rows `[from, from + count)` of a folder in backend-sized pages. */
  async function fetchRows(
    scanId: number,
    id: number,
    mode: SizeMode,
    from: number,
    count: number,
  ) {
    const rows: NodeRow[] = [];
    let total = from;
    while (rows.length < count) {
      const limit = Math.min(PAGE_SIZE, count - rows.length);
      const page = await api.getChildren(scanId, id, mode, 'sizeDesc', from + rows.length, limit);
      total = page.total;
      rows.push(...page.items);
      if (page.items.length < limit || from + rows.length >= page.total) break;
    }
    return { rows, total };
  }

  async function loadMore(id: number) {
    const scanId = results.scanId;
    if (scanId === null || loading.has(id)) return;
    const gen = generation;
    const have = pages.get(id)?.rows ?? [];
    setLoading(id, true);
    try {
      const got = await fetchRows(scanId, id, results.sizeMode, have.length, PAGE_SIZE);
      if (gen !== generation) return;
      withPage(id, { rows: [...have, ...got.rows], total: got.total });
    } catch (e) {
      if (gen === generation) fail(e);
    } finally {
      if (gen === generation) setLoading(id, false);
    }
  }

  async function expand(id: number) {
    const next = new Set(expanded);
    next.add(id);
    expanded = next;
    if (!pages.has(id)) await loadMore(id);
  }

  function collapse(id: number) {
    const next = new Set(expanded);
    next.delete(id);
    expanded = next;
    // Never leave the cursor on a row that just disappeared.
    if (!flattenTree(root!, next, pages).some((r) => r.key === cursorKey)) {
      cursorKey = nodeKey(id);
    }
  }

  function toggle(row: NodeRow) {
    if (expanded.has(row.id)) collapse(row.id);
    else void expand(row.id);
  }

  /** Reset for a new scan, or re-query every loaded folder after a size mode change. */
  async function refresh(scanId: number | null, mode: SizeMode) {
    const gen = ++generation;
    error = null;
    if (scanId === null) {
      loadedScan = null;
      root = null;
      pages = new Map();
      expanded = new Set([ROOT]);
      loading = new Set();
      return;
    }
    const sameScan = loadedScan === scanId;
    loadedScan = scanId;
    const keep = sameScan ? pages : new Map<number, ChildPage<NodeRow>>();
    if (!sameScan) {
      root = null;
      expanded = new Set([ROOT]);
      pages = new Map();
      cursorKey = nodeKey(ROOT);
      loading = new Set();
    }
    try {
      const details = await api.getNode(scanId, ROOT);
      if (gen !== generation) return;
      root = details.row;
      const ids = sameScan ? [...keep.keys()] : [ROOT];
      const next = new Map<number, ChildPage<NodeRow>>();
      await Promise.all(
        ids.map(async (id) => {
          const want = Math.max(keep.get(id)?.rows.length ?? 0, PAGE_SIZE);
          const got = await fetchRows(scanId, id, mode, 0, want);
          next.set(id, got);
        }),
      );
      if (gen !== generation) return;
      pages = next;
    } catch (e) {
      if (gen === generation) fail(e);
    }
  }

  $effect(() => {
    const scanId = results.scanId;
    const mode = results.sizeMode;
    void selection.version; // an action ran: re-query rows (removed flags)
    untrack(() => void refresh(scanId, mode));
  });

  /**
   * Expands every ancestor of the current folder (loading more pages until its row exists),
   * puts the cursor on it and scrolls it into view. Keeps the tree in step with the treemap.
   */
  async function revealCurrent(chain: number[]) {
    const gen = generation;
    const target = chain[chain.length - 1]!;
    for (let i = 0; i < chain.length - 1; i++) {
      const id = chain[i]!;
      const child = chain[i + 1]!;
      if (!expanded.has(id)) {
        const next = new Set(expanded);
        next.add(id);
        expanded = next;
      }
      if (!pages.has(id)) await loadMore(id);
      for (;;) {
        if (gen !== generation) return;
        const page = pages.get(id);
        if (!page || page.rows.some((r) => r.id === child) || page.rows.length >= page.total) break;
        const before = page.rows.length;
        await loadMore(id);
        if ((pages.get(id)?.rows.length ?? 0) <= before) break;
      }
    }
    if (gen !== generation) return;
    await tick();
    const index = indexOfKey(flat, nodeKey(target));
    if (index < 0) return;
    cursorKey = nodeKey(target);
    if (viewport) {
      const top = scrollToReveal(index, viewport.scrollTop, viewport.clientHeight, ROW_HEIGHT);
      if (top !== viewport.scrollTop) viewport.scrollTop = top;
    }
  }

  $effect(() => {
    const crumbs = results.crumbs;
    const focus = results.focusNode;
    const loaded = root !== null;
    const last = crumbs[crumbs.length - 1];
    if (!loaded || !last || last.id !== focus) return;
    const chain = crumbs.map((c) => c.id);
    untrack(() => void revealCurrent(chain));
  });

  function openMenu(e: MouseEvent) {
    const scanId = results.scanId;
    if (scanId === null) return;
    const el = (e.target as Element).closest<HTMLElement>('[data-node-id]');
    let node: number;
    let x = e.clientX;
    let y = e.clientY;
    if (el) {
      node = Number(el.dataset.nodeId);
      cursorKey = nodeKey(node);
    } else {
      // Keyboard (Menu key / Shift+F10): anchor at the cursor row.
      const cur = flat[cursorIndex];
      if (!cur || cur.type !== 'node') return;
      node = cur.row.id;
      const rowEl = document.getElementById(rowId(cur));
      const box = (rowEl ?? viewport)?.getBoundingClientRect();
      x = (box?.left ?? 0) + 24;
      y = (box?.bottom ?? 0) - 4;
    }
    e.preventDefault();
    contextMenu.show(scanId, node, x, y);
  }

  function activate(row: NodeRow) {
    results.select(row.id);
    if (row.kind === 'dir') results.focus(row.id);
  }

  function setCursor(index: number) {
    const target = flat[Math.max(0, Math.min(flat.length - 1, index))];
    if (!target) return;
    cursorKey = target.key;
    if (viewport) {
      const top = scrollToReveal(
        flat.indexOf(target),
        viewport.scrollTop,
        viewport.clientHeight,
        ROW_HEIGHT,
      );
      if (top !== viewport.scrollTop) viewport.scrollTop = top;
    }
  }

  function onKeydown(event: KeyboardEvent) {
    if (flat.length === 0) return;
    const current = flat[cursorIndex];
    if (!current) return;
    const key = event.key;
    let handled = true;
    if (key === 'ArrowDown') setCursor(cursorIndex + 1);
    else if (key === 'ArrowUp') setCursor(cursorIndex - 1);
    else if (key === 'Home') setCursor(0);
    else if (key === 'End') setCursor(flat.length - 1);
    else if (key === 'PageDown')
      setCursor(cursorIndex + Math.max(1, Math.floor(viewportHeight / ROW_HEIGHT) - 1));
    else if (key === 'PageUp')
      setCursor(cursorIndex - Math.max(1, Math.floor(viewportHeight / ROW_HEIGHT) - 1));
    else if (key === 'ArrowRight') {
      if (current.type === 'node' && current.expandable) {
        if (!current.expanded) void expand(current.row.id);
        else setCursor(cursorIndex + 1);
      }
    } else if (key === 'ArrowLeft') {
      if (current.type === 'node' && current.expanded) collapse(current.row.id);
      else {
        const parent = current.parent;
        if (parent !== null) setCursor(indexOfKey(flat, nodeKey(parent)));
      }
    } else if (key === 'Enter' || key === ' ') {
      if (current.type === 'more') void loadMore(current.parent);
      else activate(current.row);
    } else handled = false;
    if (handled) event.preventDefault();
  }

  function onScroll(event: Event) {
    scrollTop = (event.currentTarget as HTMLElement).scrollTop;
  }

  function rowId(r: FlatRow<NodeRow>): string {
    return `tree-row-${r.key}`;
  }

  /** Rows that can be picked for an action (the backend applies the real gates). */
  function pickable(row: NodeRow): boolean {
    return row.id !== ROOT && !row.removed && (row.kind === 'dir' || row.kind === 'file');
  }

  function kindLabel(row: NodeRow): string | null {
    if (row.kind === 'linkExtra') return t('tree.kind.link');
    if (row.kind === 'unexpanded') return t('tree.kind.unexpanded');
    if (row.kind === 'notFollowed') return t('tree.kind.notFollowed');
    if (row.kind === 'folderFiles') return t('tree.kind.folderFiles');
    return null;
  }

  function percent(row: NodeRow, parentRow: NodeRow | null): number {
    if (parentRow === null) return 100;
    const total = sizeOf(parentRow, results.sizeMode);
    if (total <= 0) return 0;
    return Math.min(100, (sizeOf(row, results.sizeMode) / total) * 100);
  }

  $effect(() => {
    if (!viewport) return;
    const el = viewport;
    viewportHeight = el.clientHeight;
    const observer = new ResizeObserver(() => (viewportHeight = el.clientHeight));
    observer.observe(el);
    return () => observer.disconnect();
  });
</script>

{#if error}
  <ErrorBanner {error} ondismiss={() => (error = null)} />
{/if}
{#if results.scanId === null}
  <p class="state">{t('results.empty')}</p>
{:else}
  <div
    class="viewport"
    role="tree"
    tabindex="0"
    aria-label={t('results.treeLabel')}
    aria-activedescendant={flat[cursorIndex] ? rowId(flat[cursorIndex]) : undefined}
    bind:this={viewport}
    onscroll={onScroll}
    onkeydown={onKeydown}
    oncontextmenu={openMenu}
  >
    {#if !root}
      <p class="state">{t('tree.loading')}</p>
    {:else}
      <div class="spacer" style:height="{flat.length * ROW_HEIGHT}px">
        <div class="window" style:transform="translateY({range.start * ROW_HEIGHT}px)">
          {#each visible as r (r.key)}
            {#if r.type === 'more'}
              <div
                id={rowId(r)}
                class="row more"
                class:cursor={cursorKey === r.key}
                role="treeitem"
                aria-selected="false"
                aria-level={r.depth + 1}
                style:height="{ROW_HEIGHT}px"
                style:padding-left="{r.depth * 16 + 24}px"
                tabindex="-1"
                onclick={() => {
                  cursorKey = r.key;
                  void loadMore(r.parent);
                }}
                onkeydown={() => {}}
              >
                {loading.has(r.parent)
                  ? t('tree.loading')
                  : t('tree.showMore', { count: fmt.number(r.remaining) })}
              </div>
            {:else}
              {@const row = r.row}
              {@const label = kindLabel(row)}
              {@const zero = row.kind === 'linkExtra'}
              <div
                id={rowId(r)}
                class="row"
                class:cursor={cursorKey === r.key}
                class:selected={results.selectedNode === row.id}
                class:current={results.focusNode === row.id}
                data-node-id={row.id}
                aria-current={results.focusNode === row.id ? 'location' : undefined}
                class:removed={row.removed}
                role="treeitem"
                aria-selected={results.selectedNode === row.id}
                aria-level={r.depth + 1}
                aria-expanded={r.expandable ? r.expanded : undefined}
                style:height="{ROW_HEIGHT}px"
                style:padding-left="{r.depth * 16 + 4}px"
                tabindex="-1"
                onclick={() => {
                  cursorKey = r.key;
                  activate(row);
                }}
                onkeydown={() => {}}
              >
                {#if r.expandable}
                  <button
                    type="button"
                    class="expander"
                    tabindex="-1"
                    aria-label={r.expanded ? t('tree.collapse') : t('tree.expand')}
                    onclick={(e) => {
                      e.stopPropagation();
                      toggle(row);
                    }}
                  >
                    {r.expanded ? '▾' : '▸'}
                  </button>
                {:else}
                  <span class="expander"></span>
                {/if}
                {#if pickable(row) && results.scanId !== null}
                  {@const scanId = results.scanId}
                  <input
                    type="checkbox"
                    class="pick"
                    tabindex="-1"
                    aria-label={t('actions.pick', { name: row.name })}
                    checked={selection.hasNode(row.id, scanId)}
                    onclick={(e) => e.stopPropagation()}
                    onchange={() => selection.toggleNode(row.id, scanId)}
                  />
                {:else}
                  <span class="pick"></span>
                {/if}
                <span class="icon" aria-hidden="true">
                  {row.kind === 'dir'
                    ? '📁'
                    : row.kind === 'file' || row.kind === 'folderFiles'
                      ? '📄'
                      : '🔗'}
                </span>
                <span class="name" title={row.name}>
                  {row.kind === 'folderFiles' ? t('tree.folderFiles') : row.name}
                </span>
                {#if row.onlineOnly}
                  <span class="tag" title={t('tree.onlineOnly')}>☁ {t('tree.onlineOnly')}</span>
                {:else if row.cloud}
                  <span class="tag" title={t('tree.cloud')}>☁</span>
                {/if}
                {#if row.removed}
                  <span class="tag kind">{t('actions.removedTag')}</span>
                {/if}
                {#if label}
                  <span class="tag kind">{label}</span>
                {/if}
                {#if row.verdict && row.verdict !== 'unclassified'}
                  {@const verdictLabel = t(`verdict.${row.verdict}` as MessageKey)}
                  <span
                    class="tag verdict v-{row.verdict}"
                    title={t('tree.verdictTitle', { verdict: verdictLabel })}
                  >
                    {verdictLabel}
                  </span>
                {/if}
                {#if (row.kind === 'dir' || row.kind === 'folderFiles') && row.fileCount !== null}
                  <span class="count">{t('tree.fileCount', { count: row.fileCount })}</span>
                {/if}
                <span class="size">{fmt.bytes(zero ? 0 : sizeOf(row, results.sizeMode))}</span>
                <span class="bar" aria-hidden="true">
                  <span class="fill" style:width="{zero ? 0 : percent(row, r.parentRow)}%"></span>
                </span>
              </div>
            {/if}
          {/each}
        </div>
      </div>
    {/if}
  </div>
{/if}

<style>
  .viewport {
    flex: 1;
    min-height: 0;
    overflow-x: hidden;
    overflow-y: auto;
    position: relative;
  }
  .spacer {
    position: relative;
  }
  .window {
    position: absolute;
    top: 0;
    left: 0;
    right: 0;
    will-change: transform;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 0.4rem;
    box-sizing: border-box;
    white-space: nowrap;
    cursor: default;
    padding-right: 0.5rem;
  }
  .row:hover {
    background: color-mix(in srgb, var(--accent) 8%, transparent);
  }
  .row.removed .name {
    text-decoration: line-through;
    opacity: 0.6;
  }
  .pick {
    flex: none;
    width: 1rem;
    margin: 0;
  }
  .row.selected {
    background: color-mix(in srgb, var(--accent) 22%, transparent);
  }
  .row.current {
    box-shadow: inset 3px 0 0 var(--accent);
    font-weight: 600;
  }
  .viewport:focus-visible .row.cursor {
    outline: 2px solid var(--accent);
    outline-offset: -2px;
  }
  .more {
    color: var(--accent);
    font-style: italic;
  }
  .expander {
    flex: none;
    width: 1.2rem;
    padding: 0;
    border: 0;
    background: none;
    color: inherit;
    font: inherit;
    text-align: center;
    cursor: pointer;
  }
  .icon {
    flex: none;
  }
  .name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .tag {
    flex: 0 1 auto;
    min-width: 0;
    max-width: 9rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 0.75rem;
    padding: 0 0.35rem;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    opacity: 0.85;
  }
  .verdict {
    border-color: var(--verdict-color, var(--border));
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
  .count {
    flex: none;
    width: 5.5rem;
    text-align: right;
    white-space: nowrap;
    font-size: 0.8rem;
    opacity: 0.7;
  }
  .size {
    flex: none;
    width: 5.5rem;
    text-align: right;
    white-space: nowrap;
    font-variant-numeric: tabular-nums;
  }
  .bar {
    flex: none;
    width: 3.5rem;
    height: 0.5rem;
    background: color-mix(in srgb, var(--fg) 12%, transparent);
    border-radius: 3px;
    overflow: hidden;
  }
  .fill {
    display: block;
    height: 100%;
    background: var(--accent);
  }
  .state {
    padding: 1rem;
    opacity: 0.8;
  }
</style>
