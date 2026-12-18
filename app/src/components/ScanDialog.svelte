<script lang="ts">
  import ScanProgress from './ScanProgress.svelte';
  import { scan } from '../lib/scan.svelte';
  import { t } from '../lib/i18n/index.svelte';

  // Blocks the whole window while a scan runs, so nothing else (another scan, actions on a
  // stale result, settings) can be started meanwhile. The only way out is Cancel.
  let dialog: HTMLDialogElement;
  let cancelling = $state(false);
  const scanning = $derived(scan.state.phase === 'scanning');

  $effect(() => {
    if (scanning && !dialog.open) {
      cancelling = false;
      dialog.showModal();
    } else if (!scanning && dialog.open) {
      dialog.close();
    }
  });

  function oncancelevent(e: Event) {
    // Esc must not dismiss the dialog while the scan is still running.
    e.preventDefault();
  }

  function onclose() {
    // A browser may still close it (e.g. a repeated Esc); reopen while scanning.
    if (scanning) dialog.showModal();
  }

  function cancel() {
    cancelling = true;
    void scan.cancel();
  }
</script>

<dialog bind:this={dialog} aria-labelledby="scan-dialog-title" oncancel={oncancelevent} {onclose}>
  {#if scanning}
    <div class="box">
      <div class="anim" aria-hidden="true">
        <svg viewBox="0 0 32 32">
          <g class="spin">
            <path class="disk" d="M15 5A11 11 0 1 0 26 16H18A3 3 0 1 1 15 13Z" />
            <circle class="hub" cx="15" cy="16" r="1.2" />
            <path class="sector" d="M15 5A11 11 0 0 1 26 16H18A3 3 0 0 0 15 13Z" />
          </g>
        </svg>
      </div>
      <h2 id="scan-dialog-title" class="visually-hidden">{t('scan.dialog.title')}</h2>
      <ScanProgress
        label={scan.target}
        snapshot={scan.state.snapshot}
        elapsedMs={scan.elapsedMs}
        {cancelling}
        fast={scan.state.fast}
        fallbackReason={scan.state.fallbackReason}
        classifying={scan.state.classifying}
        oncancel={cancel}
      />
    </div>
  {/if}
</dialog>

<style>
  dialog {
    width: min(30rem, calc(100vw - 2rem));
    padding: 0;
    color: var(--fg);
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--radius);
  }
  dialog::backdrop {
    background: rgb(0 0 0 / 0.45);
  }
  .box {
    padding: 1.25rem;
  }
  .anim {
    display: flex;
    justify-content: center;
    margin-bottom: 0.75rem;
  }
  svg {
    width: 5rem;
    height: 5rem;
    overflow: visible;
  }
  .disk {
    fill: #2aa9b5;
  }
  .hub {
    fill: #173f56;
  }
  .sector {
    fill: #f2b33d;
    animation: lift 1.6s ease-in-out infinite;
  }
  .spin {
    transform-origin: 15px 16px;
    animation: spin 4.8s linear infinite;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  @keyframes lift {
    0%,
    100% {
      transform: translate(0, 0);
    }
    50% {
      transform: translate(3px, -3px);
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .spin,
    .sector {
      animation: none;
    }
    .sector {
      transform: translate(3px, -3px);
    }
  }
</style>
