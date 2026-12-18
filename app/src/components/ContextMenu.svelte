<script lang="ts">
  import { tick } from 'svelte';
  import { placeMenu } from '../lib/contextMenu';
  import { t } from '../lib/i18n/index.svelte';
  import { contextMenu } from '../lib/stores/contextMenu.svelte';
  import ErrorBanner from './ErrorBanner.svelte';

  const menu = $derived(contextMenu.open);
  let el: HTMLDivElement | undefined = $state();
  let pos = $state({ x: 0, y: 0 });
  let returnFocus: HTMLElement | null = null;

  $effect(() => {
    const m = menu;
    if (!m) return;
    returnFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    pos = { x: m.x, y: m.y };
    let live = true;
    void tick().then(() => {
      if (!live || !el) return;
      const r = el.getBoundingClientRect();
      pos = placeMenu(m.x, m.y, r.width, r.height, window.innerWidth, window.innerHeight);
      el.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
    });
    const close = () => contextMenu.close();
    const onDown = (e: PointerEvent) => {
      if (!(e.target instanceof Node && el?.contains(e.target))) close();
    };
    window.addEventListener('pointerdown', onDown, true);
    window.addEventListener('scroll', close, true);
    window.addEventListener('wheel', close, { capture: true, passive: true });
    window.addEventListener('blur', close);
    window.addEventListener('resize', close);
    return () => {
      live = false;
      window.removeEventListener('pointerdown', onDown, true);
      window.removeEventListener('scroll', close, true);
      window.removeEventListener('wheel', close, true);
      window.removeEventListener('blur', close);
      window.removeEventListener('resize', close);
      if (returnFocus?.isConnected) returnFocus.focus();
    };
  });

  function onKeydown(e: KeyboardEvent) {
    if (e.key === 'Escape' || e.key === 'Tab') {
      e.preventDefault();
      e.stopPropagation();
      contextMenu.close();
    }
  }
</script>

{#if menu}
  <div
    bind:this={el}
    class="menu"
    role="menu"
    tabindex="-1"
    aria-label={t('contextMenu.label')}
    style:left="{pos.x}px"
    style:top="{pos.y}px"
    onkeydown={onKeydown}
    oncontextmenu={(e) => e.preventDefault()}
  >
    <button
      type="button"
      role="menuitem"
      onclick={() => void contextMenu.reveal(menu.scanId, menu.node)}
    >
      {t('contextMenu.reveal')}
    </button>
  </div>
{/if}
{#if contextMenu.error}
  <div class="toast">
    <ErrorBanner error={contextMenu.error} ondismiss={() => contextMenu.clearError()} />
  </div>
{/if}

<style>
  .menu {
    position: fixed;
    z-index: 1000;
    min-width: 11rem;
    padding: 0.25rem;
    background: var(--surface);
    color: var(--fg);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    box-shadow: 0 4px 16px rgba(0, 0, 0, 0.25);
  }
  .menu button {
    display: block;
    width: 100%;
    padding: 0.35rem 0.6rem;
    text-align: left;
    font: inherit;
    color: inherit;
    background: none;
    border: 0;
    border-radius: var(--radius);
    cursor: pointer;
  }
  .menu button:hover,
  .menu button:focus-visible {
    background: color-mix(in srgb, var(--accent) 20%, transparent);
    outline: none;
  }
  .toast {
    position: fixed;
    z-index: 1001;
    left: 50%;
    bottom: 1rem;
    transform: translateX(-50%);
    max-width: min(40rem, 90vw);
  }
</style>
