<!-- Suggested values below a field; one click takes a value over. -->
<script lang="ts">
  import { t } from '../../lib/i18n'
  import Icon from '../components/Icon.svelte'
  let { items, field, onpick }: { items: { key: string | number; label: string }[]; field: string; onpick: (key: any) => void } = $props()
</script>

{#if items.length}
  <div class="sug" role="group" aria-label="{t('m.workspace.suggested')}: {field}">
    <span>{t('m.workspace.suggested')}</span>
    {#each items as x (x.key)}
      <button type="button" data-suggest={x.key} title={t('m.workspace.suggestion_accept', { PH: x.label })} aria-label={t('m.workspace.suggestion_accept', { PH: x.label })} onclick={() => onpick(x.key)}><Icon name="plus-lg" /><span class="nm">{x.label}</span></button>
    {/each}
  </div>
{/if}

<style>
  .sug {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px;
    margin-top: 5px;
    color: var(--d2-text-3);
    font-size: var(--d2-fs-xs);
  }
  button {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    max-width: 100%;
    min-height: 24px;
    padding: 0 8px;
    border: 1px dashed var(--d2-accent);
    border-radius: var(--d2-r-pill);
    background: var(--d2-surface);
    color: var(--d2-accent-text);
    font-size: var(--d2-fs-xs);
    font-weight: 500;
    cursor: pointer;
  }
  button:hover {
    border-style: solid;
    background: var(--d2-accent-soft);
  }
  .nm {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
</style>
