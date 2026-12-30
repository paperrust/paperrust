<!-- Bar on a home page component while customizing: grip, name, chart type (only for charts), move and hide. -->
<script lang="ts">
  import { t, msg } from '../../lib/i18n'
  import Icon from '../components/Icon.svelte'
  import { LABEL } from './labels'
  import type { ChartKind, WidgetId } from './widgets'

  let { id, first, last, chart = undefined, onmove, onhide, onchart = undefined }: { id: WidgetId; first: boolean; last: boolean; chart?: ChartKind; onmove: (delta: number) => void; onhide: () => void; onchart?: (c: ChartKind) => void } = $props()
  const KINDS: [ChartKind, string][] = [
    ['bar', msg('m.home.chart_bars')],
    ['donut', msg('m.home.chart_donut')],
  ]
  const name = $derived(t(LABEL[id][0]))
</script>

<div class="bar" title={t('m.home.drag_to_move')}>
  <span class="grip" aria-hidden="true">⋮⋮</span>
  <strong>{name}</strong>
  {#if chart && onchart}
    <span class="seg" role="group" aria-label={t('m.home.chart_type')}>
      {#each KINDS as [k, label] (k)}
        <button class:on={chart === k} aria-pressed={chart === k} id="d2-chart-{k}" onclick={() => chart !== k && onchart(k)}>{t(label)}</button>
      {/each}
    </span>
  {/if}
  <button class="d2-btn ghost sm icon up" disabled={first} onclick={() => onmove(-1)} aria-label={`${t('m.settings.move_up')}: ${name}`} title={t('m.settings.move_up')}><Icon name="sort-up" /></button>
  <button class="d2-btn ghost sm icon down" disabled={last} onclick={() => onmove(1)} aria-label={`${t('m.settings.move_down')}: ${name}`} title={t('m.settings.move_down')}><Icon name="sort-down" /></button>
  <button class="d2-btn ghost sm icon hide" onclick={onhide} aria-label={t('m.home.hide_widget', { PH: name })} title={t('m.home.hide_widget', { PH: name })}><Icon name="x-lg" /></button>
</div>

<style>
  .bar {
    flex: none;
    display: flex;
    align-items: center;
    gap: var(--d2-s1);
    padding: 2px var(--d2-s2);
    border-radius: var(--d2-r1);
    background: var(--d2-accent-soft);
    font-size: var(--d2-fs-sm);
    user-select: none;
  }
  .grip {
    width: 16px;
    color: var(--d2-text-2);
    letter-spacing: -3px;
    text-align: center;
  }
  strong {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .seg {
    flex: none;
    display: inline-flex;
    border: 1px solid var(--d2-border-strong);
    border-radius: var(--d2-r1);
    overflow: hidden;
  }
  .seg button {
    padding: 1px var(--d2-s2);
    border: 0;
    background: var(--d2-surface);
    color: var(--d2-text-2);
    font-size: var(--d2-fs-xs);
    cursor: pointer;
  }
  .seg button + button {
    border-left: 1px solid var(--d2-border-strong);
  }
  .seg button.on {
    background: var(--d2-accent);
    color: var(--d2-on-accent);
    font-weight: 600;
  }
  .seg button:focus-visible {
    outline: 2px solid var(--d2-accent);
    outline-offset: -2px;
  }
  .seg button.on:focus-visible {
    outline-color: var(--d2-on-accent);
  }
</style>
