<!-- Menu of the date filter: date of the document and date added, each as a relative date ("Last 30 days") or from/to. -->
<script lang="ts">
  import { t } from '../../lib/i18n'
  import { ws } from '../stores/workspace.svelte'
  import { RELATIVE_DATES, getDateFilter, setDateFilter, type DateFilter, type DateKind } from '../lib/filter-extra'

  const set = (kind: DateKind, next: Partial<DateFilter>) => ws.apply({ rules: setDateFilter(ws.state.rules, kind, next) })
  const KINDS: { kind: DateKind; label: string }[] = [
    { kind: 'created', label: t('common.created') },
    { kind: 'added', label: t('common.added') },
  ]
</script>

{#each KINDS as k (k.kind)}
  {@const f = getDateFilter(ws.state.rules, k.kind)}
  <fieldset>
    <legend class="d2-label">{k.label}</legend>
    <select class="d2-select" id="d2-date-{k.kind}" aria-label="{k.label}: {t('ui.relative_dates')}" value={f.relative ?? ''} onchange={(e) => set(k.kind, { relative: e.currentTarget.value || null })}>
      <option value="">{f.from || f.to ? t('common.range') : t('m.workspace.any_time')}</option>
      {#each RELATIVE_DATES as r (r.q)}<option value={r.q}>{t(r.label)}</option>{/each}
    </select>
    <div class="range">
      <label><span>{t('common.from')}</span><input class="d2-input" type="date" id="d2-date-{k.kind}-from" value={f.from} onchange={(e) => set(k.kind, { from: e.currentTarget.value })} /></label>
      <label><span>{t('common.to')}</span><input class="d2-input" type="date" id="d2-date-{k.kind}-to" value={f.to} onchange={(e) => set(k.kind, { to: e.currentTarget.value })} /></label>
    </div>
  </fieldset>
{/each}

<style>
  fieldset {
    min-width: 0;
    margin: 0;
    padding: var(--d2-s2);
    border: 0;
  }
  .range {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: var(--d2-s2);
    margin-top: var(--d2-s1);
  }
  label {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
    font-size: var(--d2-fs-sm);
  }
</style>
