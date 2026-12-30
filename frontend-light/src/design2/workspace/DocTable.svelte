<!-- Table of the documents with the columns of stores/listmode. Takes the whole width; with an open document the compact list
     (DocList) stands in its place. A click on a column name sorts, rows work like those of the list. -->
<script lang="ts">
  import { locale, t } from '../../lib/i18n'
  import { api } from '../../api/client'
  import type { Document } from '../../api/v1'
  import { data } from '../../stores/data.svelte'
  import { COLUMNS, columnField, columnSort } from '../lib/list-columns'
  import { fieldText } from '../lib/field-value'
  import { docTitles } from '../stores/doc-titles.svelte'
  import { hoverPreview } from '../stores/hover-preview.svelte'
  import { listMode } from '../stores/listmode.svelte'
  import { ws } from '../stores/workspace.svelte'
  import Icon from '../components/Icon.svelte'
  import MarkedTitle from './MarkedTitle.svelte'
  import SearchMatch from './SearchMatch.svelte'

  let el: HTMLDivElement
  let sentinel: HTMLDivElement | undefined = $state()
  const cols = $derived(listMode.columns)
  const allSelected = $derived(ws.total !== null && ws.total > 0 && ws.selected.length >= ws.total)

  $effect(() => {
    if (!sentinel) return
    const io = new IntersectionObserver((e) => e[0]?.isIntersecting && ws.loadMore(), { root: el, rootMargin: '300px' })
    io.observe(sentinel)
    return () => io.disconnect()
  })
  // titles for the columns with document links
  $effect(() => {
    const links = cols.map(columnField).filter((f) => f !== null && fieldOf(f)?.data_type === 'documentlink')
    if (links.length) docTitles.ensure(ws.docs.flatMap((d) => (d.custom_fields ?? []).filter((c) => links.includes(c.field)).flatMap((c) => (Array.isArray(c.value) ? (c.value as number[]) : []))))
  })

  const fieldOf = (id: number) => data.customFields.find((f) => f.id === id)
  const label = (c: string) => {
    const f = columnField(c)
    return f === null ? t(COLUMNS[c].name) : (fieldOf(f)?.name ?? c)
  }
  const numeric = (c: string) => {
    const f = columnField(c)
    return f === null ? c === 'asn' || c === 'pagecount' || c === 'note' : ['integer', 'float', 'monetary'].includes(fieldOf(f)?.data_type ?? '')
  }
  const fmt = new Intl.DateTimeFormat(locale(), { year: 'numeric', month: 'short', day: 'numeric' })
  const date = (s: string | undefined) => (s ? fmt.format(new Date(s.length === 10 ? s + 'T00:00:00' : s)) : '')
  const user = (id: number | null) => {
    const u = id === null ? undefined : (data.users.get(id) as { username?: string; first_name?: string; last_name?: string } | undefined)
    return u ? [u.first_name, u.last_name].filter(Boolean).join(' ') || u.username || '' : ''
  }
  function text(d: Document, c: string): string {
    switch (c) {
      case 'created':
        return date(d.created)
      case 'added':
        return date(d.added)
      case 'correspondent':
        return data.correspondents.get(d.correspondent ?? -1)?.name ?? ''
      case 'documenttype':
        return data.documentTypes.get(d.document_type ?? -1)?.name ?? ''
      case 'storagepath':
        return data.storagePaths.get(d.storage_path ?? -1)?.name ?? ''
      case 'note':
        return d.notes?.length ? String(d.notes.length) : ''
      case 'owner':
        return user(d.owner)
      case 'shared':
        return d.is_shared_by_requester ? t('common.yes') : ''
      case 'asn':
        return d.archive_serial_number === null ? '' : String(d.archive_serial_number)
      case 'pagecount':
        return d.page_count ? String(d.page_count) : ''
    }
    const f = columnField(c)
    return f === null ? '' : fieldText(fieldOf(f), d.custom_fields?.find((x) => x.field === f)?.value, { locale: locale(), yes: t('common.yes'), no: t('common.no'), title: (id) => docTitles.get(id) })
  }
  function sort(c: string) {
    const field = columnSort(c)
    if (field) ws.apply(ws.state.sortField === field ? { sortReverse: !ws.state.sortReverse } : { sortField: field, sortReverse: false })
  }
  function focusRow(i: number) {
    const n = Math.max(0, Math.min(ws.docs.length - 1, i))
    ws.focusIndex = n
    const row = el?.querySelector<HTMLElement>(`[data-i="${n}"]`)
    row?.focus()
    row?.scrollIntoView({ block: 'nearest' })
  }
  function onkeydown(e: KeyboardEvent, i: number, d: Document) {
    if (e.target !== e.currentTarget) return
    const to = { ArrowDown: i + 1, ArrowUp: i - 1, Home: 0, End: ws.docs.length - 1 }[e.key]
    if (to !== undefined) focusRow(to)
    else if (e.key === 'Enter' || e.key === ' ') ws.open(d.id)
    else return
    e.preventDefault()
  }
</script>

<div class="wrap d2-scroll" bind:this={el} id="d2-doclist">
  <table id="d2-doctable" aria-busy={ws.loading} aria-label={t('common.documents_2')}>
    <thead>
      <tr>
        <th class="cb"><input type="checkbox" checked={allSelected} indeterminate={ws.selected.length > 0 && !allSelected} aria-label={t('common.select_all')} title={t('common.select_all')} onchange={() => (ws.selected.length ? ws.clearSelection() : ws.selectAll())} /></th>
        {#each cols as c (c)}
          {@const field = columnSort(c)}
          {@const on = field !== null && ws.state.sortField === field}
          <th class:num={numeric(c)} aria-sort={on ? (ws.state.sortReverse ? 'descending' : 'ascending') : undefined} data-col={c}>
            {#if field}
              <button class="sortbtn" class:on onclick={() => sort(c)}>{label(c)}{#if on}<Icon name={ws.state.sortReverse ? 'arrow-down' : 'arrow-up'} />{/if}</button>
            {:else}<span>{label(c)}</span>{/if}
          </th>
        {/each}
      </tr>
    </thead>
    <tbody>
      {#each ws.docs as d, i (d.id)}
        {@const sel = ws.selected.includes(d.id)}
        <tr
          class:sel
          tabindex={i === ws.focusIndex ? 0 : -1}
          data-i={i}
          data-id={d.id}
          aria-selected={sel}
          onclick={(e) => { ws.click(d.id, { shift: e.shiftKey, ctrl: e.ctrlKey || e.metaKey }); ws.focusIndex = i }}
          onkeydown={(e) => onkeydown(e, i, d)}
        >
          <td class="cb"><input type="checkbox" checked={sel} onclick={(e) => e.stopPropagation()} onchange={() => ws.toggle(d.id)} aria-label={t('m.workspace.select', { PH: d.title })} tabindex="-1" /></td>
          {#each cols as c (c)}
            {#if c === 'title'}
              <td class="title">
                <div class="tt">
                  <img src={api.thumbUrl(d.id)} alt="" loading="lazy" decoding="async" width="26" height="34" {...hoverPreview.on(d)} />
                  <div><span class="nm"><MarkedTitle title={d.title} /></span><SearchMatch doc={d} /></div>
                </div>
              </td>
            {:else if c === 'tag'}
              <td><div class="tags">{#each d.tags as id (id)}{@const tag = data.tags.get(id)}{#if tag}<span class="d2-chip" style:background={tag.color} style:color={tag.text_color}>{tag.name}</span>{/if}{/each}</div></td>
            {:else}
              {@const v = text(d, c)}
              <td class:num={numeric(c)} title={v}>{v}</td>
            {/if}
          {/each}
        </tr>
      {/each}
    </tbody>
  </table>
  {#if ws.hasMore}<div class="more" bind:this={sentinel} aria-hidden="true">{t('common.loading')}</div>{/if}
  {#if !ws.loading && !ws.error && !ws.docs.length}
    <div class="d2-empty"><Icon name="files" size="2rem" /><p>{t('common.no_documents_found')}</p></div>
  {/if}
  {#if ws.error}
    <div class="d2-empty err" role="alert"><Icon name="exclamation-triangle" size="2rem" /><p>{ws.error}</p><button class="d2-btn" onclick={() => ws.reload()}>{t('common.retry')}</button></div>
  {/if}
</div>

<style>
  .wrap {
    flex: 1;
  }
  table {
    width: 100%;
    border-collapse: separate;
    border-spacing: 0;
    font-size: var(--d2-fs-sm);
  }
  th {
    position: sticky;
    top: 0;
    z-index: 2;
    padding: 0 var(--d2-s2);
    height: 34px;
    border-bottom: 1px solid var(--d2-border);
    background: var(--d2-surface);
    color: var(--d2-text-2);
    font-weight: 600;
    text-align: left;
    white-space: nowrap;
  }
  .sortbtn {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 28px;
    margin: 0 -6px;
    padding: 0 6px;
    border: 0;
    border-radius: var(--d2-r1);
    background: none;
    color: inherit;
    font-weight: inherit;
    cursor: pointer;
  }
  .sortbtn:hover {
    background: var(--d2-surface-2);
  }
  .sortbtn.on {
    color: var(--d2-accent-text);
  }
  td {
    max-width: 260px;
    padding: var(--d2-row-pad-y) var(--d2-s2);
    border-bottom: 1px solid var(--d2-border);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .num {
    text-align: right;
    font-variant-numeric: tabular-nums;
  }
  .cb {
    width: 36px;
    padding-left: var(--d2-s3);
  }
  .cb input {
    display: block;
    width: 16px;
    height: 16px;
    accent-color: var(--d2-accent);
  }
  tbody tr {
    cursor: pointer;
    outline: none;
  }
  tbody tr:hover {
    background: var(--d2-surface-2);
  }
  tbody tr:focus-visible {
    box-shadow: inset 0 0 0 2px var(--d2-accent);
  }
  tbody tr.sel {
    background: var(--d2-surface-3);
  }
  .title {
    max-width: 520px;
    min-width: 220px;
  }
  .tt {
    display: flex;
    align-items: center;
    gap: var(--d2-s2);
  }
  .tt > div {
    min-width: 0;
  }
  .tt img {
    flex: none;
    border: 1px solid var(--d2-border);
    border-radius: 3px;
    background: var(--d2-surface-2);
    object-fit: cover;
    object-position: top;
  }
  :global([data-theme='dark']) .tt img {
    filter: brightness(0.85);
  }
  .nm {
    display: block;
    overflow: hidden;
    color: var(--d2-text);
    font-size: var(--d2-fs-md);
    font-weight: 600;
    text-overflow: ellipsis;
  }
  .tags {
    display: flex;
    gap: 4px;
  }
  .tags .d2-chip {
    flex: none;
  }
  .more {
    padding: var(--d2-s3);
    color: var(--d2-text-3);
    text-align: center;
  }
  .err {
    color: var(--d2-danger);
  }
</style>
