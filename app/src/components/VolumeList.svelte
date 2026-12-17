<script lang="ts">
  import type { VolumeEntry } from '../lib/api';
  import { usedFraction } from '../lib/scan';
  import { fmt, t, type MessageKey } from '../lib/i18n/index.svelte';

  let {
    volumes,
    selected,
    onselect,
  }: { volumes: VolumeEntry[]; selected: string | null; onselect: (mountPath: string) => void } =
    $props();

  function fsName(kind: VolumeEntry['info']['fsKind']): string {
    return typeof kind === 'string' ? kind.toUpperCase() : kind.other;
  }
</script>

<ul role="radiogroup" aria-label={t('scan.heading')}>
  {#each volumes as v (v.mountPath)}
    {@const pct = Math.round(usedFraction(v.info.total, v.info.free) * 100)}
    {@const blocked = v.locked || v.cloudDrive !== null}
    <li>
      <label class:disabled={blocked} class:selected={selected === v.mountPath}>
        <input
          type="radio"
          name="volume"
          value={v.mountPath}
          checked={selected === v.mountPath}
          disabled={blocked}
          onchange={() => onselect(v.mountPath)}
        />
        <span class="main">
          <strong>{v.mountPath} {v.info.label || t('volume.unlabeled')}</strong>
          <span class="meta">
            {fsName(v.info.fsKind)} · {t(`volume.type.${v.driveType}` as MessageKey)}
          </span>
        </span>
        {#if v.locked}
          <span class="locked">{t('scan.volume.locked')}</span>
        {:else if v.cloudDrive !== null}
          <span class="locked">{t('scan.volume.cloudDrive')}</span>
        {:else}
          <span class="usage">
            <span class="bar" aria-hidden="true">
              <span class="fill" style:width="{pct}%"></span>
            </span>
            <span class="meta">
              {t('volume.used', { used: fmt.bytes(v.info.total - v.info.free) })} ·
              {t('volume.free', { free: fmt.bytes(v.info.free) })} ({fmt.bytes(v.info.total)})
            </span>
          </span>
        {/if}
      </label>
    </li>
  {/each}
</ul>

<style>
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 0.5rem;
  }
  label {
    display: grid;
    grid-template-columns: auto 1fr minmax(12rem, 20rem);
    align-items: center;
    gap: 0.75rem;
    padding: 0.6rem 0.9rem;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    cursor: pointer;
  }
  label.selected {
    border-color: var(--accent);
    box-shadow: 0 0 0 1px var(--accent);
  }
  label.disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }
  .main,
  .usage {
    display: grid;
    gap: 0.25rem;
  }
  .meta {
    font-size: 0.85em;
    opacity: 0.75;
  }
  .bar {
    height: 0.5rem;
    background: var(--border);
    border-radius: 999px;
    overflow: hidden;
  }
  .fill {
    display: block;
    height: 100%;
    background: var(--accent);
  }
  .locked {
    justify-self: end;
    color: var(--danger-fg);
    font-weight: 600;
  }
</style>
