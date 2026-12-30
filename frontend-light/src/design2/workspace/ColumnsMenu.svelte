<!-- Choose the columns of the table: tick to show, arrows to move. -->
<script lang="ts">
  import { tick } from 'svelte'
  import { t } from '../../lib/i18n'
  import { data } from '../../stores/data.svelte'
  import { session } from '../../stores/settings.svelte'
  import { COLUMNS, columnField, fieldColumn, moveColumn, toggleColumn } from '../lib/list-columns'
  import { listMode } from '../stores/listmode.svelte'
  import Icon from '../components/Icon.svelte'
  import Menu from '../components/Menu.svelte'

  let open = $state(false)
  // the entry moves to the other list: keep the focus on it, else keys no longer reach the menu
  let box: HTMLDivElement
  async function toggle(c: string) {
    listMode.setColumns(toggleColumn(cols, c))
    await tick()
    box.querySelector<HTMLElement>(`[data-col="${c}"]`)?.focus({ preventScroll: true })
  }
  const cols = $derived(listMode.columns)
  const nameOf = (c: string) => {
    const f = columnField(c)
    return f === null ? t(COLUMNS[c].name) : (data.customFields.find((x) => x.id === f)?.name ?? c)
  }
  const others = $derived([...Object.keys(COLUMNS), ...(session.can('view', 'customfield') ? data.customFields.map((f) => fieldColumn(f.id)) : [])].filter((c) => !cols.includes(c)))
</script>

<div class="pop" bind:this={box}>
  <button class="d2-btn sm" id="d2-columns" aria-expanded={open} onclick={() => (open = !open)}><Icon name="layout-three-columns" />{t('tools.columns')}</button>
  {#if open}
    <Menu onclose={() => (open = false)} label={t('tools.columns')} width="280px">
      {#each cols as c, i (c)}
        <div class="colrow">
          <label class="d2-check"><input type="checkbox" checked data-col={c} disabled={cols.length === 1} onchange={() => toggle(c)} /><span>{nameOf(c)}</span></label>
          <button class="d2-btn ghost sm icon" disabled={i === 0} title={t('m.workspace.column_left', { PH: nameOf(c) })} aria-label={t('m.workspace.column_left', { PH: nameOf(c) })} onclick={() => listMode.setColumns(moveColumn(cols, c, -1))}><Icon name="arrow-up" /></button>
          <button class="d2-btn ghost sm icon" disabled={i === cols.length - 1} title={t('m.workspace.column_right', { PH: nameOf(c) })} aria-label={t('m.workspace.column_right', { PH: nameOf(c) })} onclick={() => listMode.setColumns(moveColumn(cols, c, 1))}><Icon name="arrow-down" /></button>
        </div>
      {/each}
      {#if others.length}<div class="d2-menu-sep"></div>{/if}
      {#each others as c (c)}
        <div class="colrow"><label class="d2-check"><input type="checkbox" data-col={c} onchange={() => toggle(c)} /><span>{nameOf(c)}</span></label></div>
      {/each}
    </Menu>
  {/if}
</div>

<style>
  .pop {
    position: relative;
    flex: none;
  }
  .colrow {
    display: flex;
    align-items: center;
    min-height: 30px;
    padding: 0 var(--d2-s2);
  }
  label {
    flex: 1;
    min-width: 0;
  }
  label span {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
</style>
