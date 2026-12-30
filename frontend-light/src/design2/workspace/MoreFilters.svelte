<!-- Menu of the rarer filters: archive serial number, duplicates, search with the query language. -->
<script lang="ts">
  import { onDestroy, untrack } from 'svelte'
  import { t } from '../../lib/i18n'
  import { ws } from '../stores/workspace.svelte'
  import { getAdvanced, getAsn, getDuplicates, setAdvanced, setAsn, setDuplicates, type AsnMode } from '../lib/filter-extra'

  const ASN: { mode: AsnMode; label: string }[] = [
    { mode: 'any', label: t('m.workspace.no_filter') },
    { mode: 'eq', label: t('filter.equals') },
    { mode: 'gt', label: t('filter.greater') },
    { mode: 'lt', label: t('filter.less') },
    { mode: 'empty', label: t('filter.empty') },
    { mode: 'set', label: t('filter.not_empty') },
  ]
  const start = untrack(() => getAsn(ws.state.rules))
  let mode = $state<AsnMode>(start.mode)
  let number = $state(start.value)
  const needsNumber = $derived(['eq', 'gt', 'lt'].includes(mode))
  const dup = $derived(getDuplicates(ws.state.rules))
  let query = $state(untrack(() => getAdvanced(ws.state.rules)))

  // typing filters after a short pause; closing the menu does not lose the last letters
  let timer: ReturnType<typeof setTimeout> | undefined
  let pending: (() => void) | null = null
  function later(fn: () => void) {
    clearTimeout(timer)
    pending = fn
    timer = setTimeout(now, 400)
  }
  function now() {
    clearTimeout(timer)
    const fn = pending
    pending = null
    fn?.()
  }
  onDestroy(now)
  const applyAsn = () => ws.apply({ rules: setAsn(ws.state.rules, { mode, value: String(number ?? '') }) })
  const applyQuery = () => query !== getAdvanced(ws.state.rules) && ws.apply({ rules: setAdvanced(ws.state.rules, query) })
</script>

<div class="more">
  <div>
    <label class="d2-label" for="d2-more-asn">{t('common.archive_serial_number')}</label>
    <div class="asn">
      <select class="d2-select" id="d2-more-asn" bind:value={mode} onchange={applyAsn}>
        {#each ASN as o (o.mode)}<option value={o.mode}>{o.label}</option>{/each}
      </select>
      {#if needsNumber}<input class="d2-input" type="number" min="0" id="d2-more-asn-value" aria-label={t('common.number')} bind:value={number} oninput={() => later(applyAsn)} />{/if}
    </div>
  </div>
  <div>
    <label class="d2-label" for="d2-more-dup">{t('common.duplicates')}</label>
    <select class="d2-select" id="d2-more-dup" value={dup === null ? '' : String(dup)} onchange={(e) => ws.apply({ rules: setDuplicates(ws.state.rules, e.currentTarget.value === '' ? null : e.currentTarget.value === 'true') })}>
      <option value="">{t('m.workspace.no_filter')}</option>
      <option value="true">{t('filter.duplicates')}</option>
      <option value="false">{t('filter.without_duplicates')}</option>
    </select>
  </div>
  <div>
    <label class="d2-label" for="d2-more-query">{t('common.advanced_search')}</label>
    <input class="d2-input" type="search" id="d2-more-query" bind:value={query} oninput={() => later(applyQuery)} onkeydown={(e) => e.key === 'Enter' && now()} autocomplete="off" spellcheck="false" aria-describedby="d2-more-query-hint" />
    <p class="d2-muted" id="d2-more-query-hint">{t('m.workspace.advanced_hint')}</p>
    <code>type:invoice AND NOT tag:paid<br />electr* OR "water bill"</code>
  </div>
</div>

<style>
  .more {
    display: flex;
    flex-direction: column;
    gap: var(--d2-s3);
    padding: var(--d2-s2);
  }
  .asn {
    display: flex;
    gap: var(--d2-s2);
  }
  .asn input {
    flex: 0 1 110px;
    min-width: 0;
  }
  p {
    margin: var(--d2-s1) 0;
    font-size: var(--d2-fs-xs);
  }
  code {
    color: var(--d2-text-2);
    font-family: var(--d2-mono);
    font-size: var(--d2-fs-xs);
  }
</style>
