<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '../lib/api';
  import type { TreemapNode } from '../lib/bindings/TreemapNode';
  import { fmt, t } from '../lib/i18n/index.svelte';
  import { contextMenu } from '../lib/stores/contextMenu.svelte';
  import { results } from '../lib/stores/results.svelte';
  import {
    hitTest,
    layoutNested,
    leafDirColor,
    LEGEND,
    rectFileColor,
    textOn,
    tileColor,
    type LayoutRect,
    type TileTheme,
  } from '../lib/treemap/nested';

  const HEADER = 20;

  let wrap: HTMLDivElement;
  let canvas: HTMLCanvasElement;
  let width = $state(0);
  let height = $state(0);
  let data = $state<TreemapNode | null>(null);
  let hover = $state<{ rect: LayoutRect; x: number; y: number } | null>(null);
  let themeTick = $state(0);

  const rects = $derived(
    data && width > 0 && height > 0
      ? layoutNested(data, { x: 0, y: 0, w: width, h: height }, { header: HEADER })
      : [],
  );

  // Fetch on data-affecting changes only; resizes just re-layout.
  $effect(() => {
    const scanId = results.scanId;
    const node = results.focusNode;
    const mode = results.sizeMode;
    if (scanId === null) {
      data = null;
      return;
    }
    let stale = false;
    api
      .getTreemap(scanId, node, mode, 3, 2000)
      .then((d) => {
        if (!stale) data = d;
      })
      .catch(() => {
        if (!stale) data = null;
      });
    return () => {
      stale = true;
    };
  });

  onMount(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const ro = new ResizeObserver((entries) => {
      const box = entries[0].contentRect;
      clearTimeout(timer);
      timer = setTimeout(() => {
        width = Math.floor(box.width);
        height = Math.floor(box.height);
      }, 50);
    });
    ro.observe(wrap);
    const mq = window.matchMedia('(prefers-color-scheme: dark)');
    const onTheme = () => themeTick++;
    mq.addEventListener('change', onTheme);
    return () => {
      clearTimeout(timer);
      ro.disconnect();
      mq.removeEventListener('change', onTheme);
    };
  });

  function label(r: LayoutRect): string {
    if (r.kind === 'other') return t('treemap.other', { count: r.otherCount ?? 0 });
    return r.kind === 'folderFiles' ? t('tree.folderFiles') : r.name;
  }

  function kindLabel(r: LayoutRect): string {
    return t(`treemap.kind.${r.kind}`);
  }

  function fill(r: LayoutRect, theme: TileTheme): string {
    switch (r.kind) {
      case 'file':
      case 'folderFiles':
        return rectFileColor(r, theme);
      case 'dir':
        return leafDirColor(r, theme);
      case 'linkExtra':
        return tileColor('otherFile', theme);
      default:
        // Unscanned mount points, links not followed and the "other" bucket: neutral + hatch.
        return tileColor('folder', theme);
    }
  }

  /** Hatched tiles: online-only files, and tiles that are not plain data. */
  function hatched(r: LayoutRect): boolean {
    return (
      (r.kind === 'file' && r.onlineOnly) ||
      r.kind === 'linkExtra' ||
      r.kind === 'unexpanded' ||
      r.kind === 'notFollowed'
    );
  }

  const theme = $derived<TileTheme>(
    (void themeTick, window.matchMedia('(prefers-color-scheme: dark)').matches) ? 'dark' : 'light',
  );

  $effect(() => {
    void themeTick;
    const sel = results.selectedNode;
    const hov = hover?.rect ?? null;
    const ctx = canvas.getContext('2d');
    if (!ctx || width <= 0 || height <= 0) return;
    const dpr = window.devicePixelRatio || 1;
    canvas.width = Math.round(width * dpr);
    canvas.height = Math.round(height * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    const css = getComputedStyle(canvas);
    const fg = css.getPropertyValue('--fg').trim() || '#000';
    const surface = css.getPropertyValue('--surface').trim() || '#fff';
    const border = css.getPropertyValue('--border').trim() || '#888';
    const accent = css.getPropertyValue('--accent').trim() || '#06f';
    ctx.clearRect(0, 0, width, height);
    const family = css.fontFamily || 'sans-serif';
    const nameFont = `600 13px ${family}`;
    const sizeFont = `12px ${family}`;
    const headFont = `600 12px ${family}`;
    ctx.textBaseline = 'middle';

    for (const r of rects) {
      if (r.framed) {
        ctx.fillStyle = surface;
        ctx.fillRect(r.x, r.y, r.w, r.h);
        ctx.strokeStyle = border;
        ctx.strokeRect(r.x + 0.5, r.y + 0.5, r.w - 1, r.h - 1);
        ctx.fillStyle = fg;
        ctx.font = headFont;
        drawText(ctx, `${label(r)}  ${fmt.bytes(r.size)}`, r.x + 5, r.y + HEADER / 2, r.w - 10);
        continue;
      }
      const color = fill(r, theme);
      const other = r.kind === 'other';
      ctx.fillStyle = color;
      ctx.globalAlpha = other ? 0.55 : 1;
      ctx.fillRect(r.x, r.y, r.w, r.h);
      ctx.globalAlpha = 1;
      // Text sits on the opaque fill, so its colour is picked against that fill.
      const ink = other ? fg : textOn(color);
      if (other || hatched(r)) hatch(ctx, r, ink);
      ctx.strokeStyle = surface;
      ctx.lineWidth = 2;
      ctx.strokeRect(r.x, r.y, r.w, r.h);
      ctx.lineWidth = 1;
      if (r.h >= 22) {
        ctx.fillStyle = ink;
        ctx.font = nameFont;
        drawText(ctx, label(r), r.x + 6, r.y + 13, r.w - 12);
        if (r.h >= 42) {
          ctx.font = sizeFont;
          ctx.globalAlpha = 0.85;
          drawText(ctx, fmt.bytes(r.size), r.x + 6, r.y + 30, r.w - 12);
          ctx.globalAlpha = 1;
        }
      }
    }
    for (const r of rects) {
      const isSel = sel !== null && r.id === sel;
      if (!isSel && r !== hov) continue;
      ctx.lineWidth = 2;
      ctx.strokeStyle = isSel ? accent : fg;
      ctx.strokeRect(r.x + 1, r.y + 1, r.w - 2, r.h - 2);
      ctx.lineWidth = 1;
    }
  });

  function drawText(
    ctx: CanvasRenderingContext2D,
    text: string,
    x: number,
    y: number,
    maxW: number,
  ): void {
    if (maxW < 24) return;
    let s = text;
    if (ctx.measureText(s).width > maxW) {
      while (s.length > 1 && ctx.measureText(s + '…').width > maxW) s = s.slice(0, -1);
      s += '…';
    }
    ctx.fillText(s, x, y);
  }

  function hatch(ctx: CanvasRenderingContext2D, r: LayoutRect, color: string): void {
    ctx.save();
    ctx.beginPath();
    ctx.rect(r.x, r.y, r.w, r.h);
    ctx.clip();
    ctx.strokeStyle = color;
    ctx.globalAlpha = 0.3;
    ctx.beginPath();
    for (let d = -r.h; d < r.w; d += 8) {
      ctx.moveTo(r.x + d, r.y + r.h);
      ctx.lineTo(r.x + d + r.h, r.y);
    }
    ctx.stroke();
    ctx.restore();
  }

  function pointer(e: MouseEvent): { x: number; y: number } {
    const b = canvas.getBoundingClientRect();
    return { x: e.clientX - b.left, y: e.clientY - b.top };
  }

  function onMove(e: MouseEvent) {
    const p = pointer(e);
    const rect = hitTest(rects, p.x, p.y);
    hover = rect ? { rect, x: p.x, y: p.y } : null;
  }

  function activate(id: number | null, kind: string) {
    if (id === null) return;
    if (kind === 'dir') results.focus(id);
    results.select(id);
  }

  function onContext(e: MouseEvent) {
    e.preventDefault();
    const scanId = results.scanId;
    const r = hitTest(rects, pointer(e).x, pointer(e).y);
    if (scanId === null || !r || r.id === null || r.kind === 'other') return;
    contextMenu.show(scanId, r.id, e.clientX, e.clientY);
  }

  function onClick(e: MouseEvent) {
    const p = pointer(e);
    const r = hitTest(rects, p.x, p.y);
    if (r) activate(r.id, r.kind);
  }
</script>

<div class="treemap">
  <div class="area" bind:this={wrap}>
    <canvas
      bind:this={canvas}
      style:width="{width}px"
      style:height="{height}px"
      aria-label={t('treemap.aria')}
      onmousemove={onMove}
      onmouseleave={() => (hover = null)}
      onclick={onClick}
      oncontextmenu={onContext}
    ></canvas>
    {#if hover}
      <div
        class="tip"
        style:left="{Math.min(hover.x + 12, Math.max(0, width - 220))}px"
        style:top="{Math.min(hover.y + 12, Math.max(0, height - 60))}px"
      >
        <strong>{label(hover.rect)}</strong>
        <div>{fmt.bytes(hover.rect.size)} · {kindLabel(hover.rect)}</div>
      </div>
    {/if}
  </div>
  <ul class="legend" aria-label={t('treemap.legend')}>
    {#each LEGEND as key (key)}
      <li>
        <span
          class="swatch"
          class:hatch={key === 'onlineOnly'}
          style:background-color={tileColor(key, theme)}
          aria-hidden="true"
        ></span>
        {t(`treemap.legend.${key}`)}
      </li>
    {/each}
  </ul>
  <ul class="sr-only" aria-label={t('treemap.list')}>
    {#each data?.children ?? [] as child, i (child.id ?? `other-${i}`)}
      <li>
        {#if child.id !== null}
          <button type="button" onclick={() => activate(child.id, child.kind)}>
            {child.name}, {fmt.bytes(child.size)}
          </button>
        {:else}
          {t('treemap.other', { count: child.otherCount ?? 0 })}, {fmt.bytes(child.size)}
        {/if}
      </li>
    {/each}
  </ul>
</div>

<style>
  .treemap {
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
    width: 100%;
    /* Fill the pane and never push the legend out of it: only the tile area shrinks. */
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }
  .area {
    position: relative;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }
  .legend {
    display: flex;
    flex-wrap: wrap;
    gap: 0.45rem 1.1rem;
    margin: 0;
    padding: 0.5rem 0.6rem 0.4rem;
    flex-shrink: 0;
    list-style: none;
    font-size: 0.78rem;
    opacity: 0.9;
  }
  .legend li {
    display: inline-flex;
    align-items: center;
    gap: 0.4rem;
    line-height: 1.4;
  }
  .swatch {
    width: 0.8rem;
    height: 0.8rem;
    border-radius: 2px;
  }
  .swatch.hatch {
    background-image: repeating-linear-gradient(
      -45deg,
      rgb(255 255 255 / 0.55) 0 2px,
      transparent 2px 4px
    );
  }
  canvas {
    display: block;
    cursor: pointer;
  }
  .tip {
    position: absolute;
    pointer-events: none;
    max-width: 220px;
    padding: 0.3rem 0.5rem;
    font-size: 0.8rem;
    background: var(--surface);
    color: var(--fg);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    overflow-wrap: anywhere;
  }
  .sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
    margin: 0;
    padding: 0;
    list-style: none;
  }
</style>
