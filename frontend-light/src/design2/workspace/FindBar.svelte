<!-- Find box of an open document (docs/DESIGN2.md §4.3b): matches in the pages with next/previous; below it where else the
     text occurs (recognized text, notes, history, other versions), a click leads there. -->
<script lang="ts">
  import { untrack } from 'svelte'
  import { t } from '../../lib/i18n'
  import { api } from '../../api/client'
  import type { AuditLogEntry, Document, DocumentNote } from '../../api/v1'
  import { findAll, snippet } from '../lib/find'
  import { historyText } from '../lib/history'
  import type { DocFind } from '../stores/find.svelte'
  import Icon from '../components/Icon.svelte'

  export type Place = 'content' | 'notes' | 'history' | 'version'
  let {
    find,
    doc,
    content,
    shown,
    notes,
    history,
    onshow,
    onmove,
    onclose,
  }: {
    find: DocFind
    doc: Document
    /** recognized text of the version shown */
    content: string
    /** version shown, null = the only one */
    shown: number | null
    notes: boolean
    history: boolean
    onshow: (place: Place, version?: number) => void
    onmove: (back: boolean) => void
    onclose: () => void
  } = $props()

  let input: HTMLInputElement | undefined = $state()
  // words taken over from the list: history and other versions are only fetched once the box is used
  let used = $state(false)
  const deep = $derived(find.open && (used || !find.auto) && find.terms.length > 0)
  let entries = $state.raw<AuditLogEntry[]>([])
  let texts = $state.raw<Record<number, string>>({})
  let loading = $state(false)
  let loadedFor = ''
  $effect(() => {
    if (!deep) return
    const ids = (doc.versions ?? []).map((v) => v.id)
    const key = `${doc.modified}|${ids}`
    if (key === loadedFor) return
    loadedFor = key
    untrack(() => void load(ids))
  })
  async function load(ids: number[]) {
    loading = true
    const log = history ? api.getHistory(doc.id).then((r) => void (entries = r), () => {}) : null
    if (ids.length > 1)
      for (const v of ids) {
        const d = await api.getDocument(doc.id, v).catch(() => null)
        if (d) texts = { ...texts, [v]: d.content ?? '' }
      }
    await log
    loading = false
  }

  const places = $derived.by(() => {
    const terms = find.terms
    if (!terms.length) return []
    const out: { place: Place; version?: number; label: string; n: number; hint: string }[] = []
    const add = (place: Place, label: string, list: string[], version?: number) => {
      const n = list.reduce((sum, s) => sum + findAll(s, terms).length, 0)
      if (n) out.push({ place, version, label, n, hint: snippet(list.find((s) => findAll(s, terms).length)!, terms) })
    }
    // the pages of a scan may have no text of their own, other files no pages
    if (!find.move || find.total === 0) add('content', t('common.content'), [content])
    if (notes) add('notes', t('common.notes'), ((doc.notes ?? []) as DocumentNote[]).map((n) => n.note))
    if (deep) {
      add('history', t('common.history'), entries.map(historyText))
      const list = doc.versions ?? []
      list.forEach((v, i) => v.id !== shown && add('version', v.version_label ? `${t('detail.versions')}: ${v.version_label}` : t('m.workspace.version_n', { PH: list.length - i }), [texts[v.id] ?? ''], v.id))
    }
    return out
  })
  const visible = $derived(find.open && (!find.auto || used || !!find.total || (places.length > 0 && (!find.move || find.total !== null))))

  $effect(() => {
    if (find.open && !find.auto) input?.focus()
  })
  $effect(() => {
    if (!find.open) used = false
  })
</script>

{#if visible}
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div class="find" id="d2-find" onkeydown={(e) => {
    if (e.key === 'Escape') {
      e.preventDefault()
      onclose()
    }
  }}>
    <div class="line" role="search" aria-label={t('m.workspace.find_document')}>
      <Icon name="search" />
      <input class="d2-input" id="d2-find-text" bind:this={input} value={find.text} placeholder={t('m.workspace.find_document')} aria-label={t('m.workspace.find_document')} autocomplete="off" spellcheck="false"
        onfocus={() => (used = true)}
        oninput={(e) => find.type(e.currentTarget.value)}
        onkeydown={(e) => {
          if (e.key === 'Enter' && !e.isComposing) {
            e.preventDefault()
            onmove(e.shiftKey)
          }
        }} />
      <span class="n" role="status" id="d2-find-count">
        {#if !find.terms.length || (find.move && find.total === null)}{''}{:else if find.total}{t('m.workspace.find_count', { PH: find.current, PH_1: find.total })}{:else if !places.length && !loading}{t('m.ui.no_results')}{/if}
      </span>
      <button type="button" class="d2-btn ghost sm icon" id="d2-find-prev" title={t('m.workspace.find_previous')} aria-label={t('m.workspace.find_previous')} disabled={!find.total} onclick={() => onmove(true)}><Icon name="chevron-up" /></button>
      <button type="button" class="d2-btn ghost sm icon" id="d2-find-next" title={t('m.workspace.find_next')} aria-label={t('m.workspace.find_next')} disabled={!find.total} onclick={() => onmove(false)}><Icon name="chevron-down" /></button>
      <button type="button" class="d2-btn ghost sm icon" id="d2-find-close" title={t('common.close')} aria-label={t('common.close')} onclick={onclose}><Icon name="x-lg" /></button>
    </div>
    {#if places.length}
      <div class="places" id="d2-find-places">
        <span class="d2-muted">{t('m.workspace.find_elsewhere')}</span>
        {#each places as p (p.place + (p.version ?? ''))}
          <button type="button" class="d2-btn sm" data-place={p.place} title={p.hint} onclick={() => onshow(p.place, p.version)}><span class="nm">{p.label}</span><span class="d2-badge">{p.n}</span></button>
        {/each}
      </div>
    {/if}
  </div>
{/if}

<style>
  .find {
    flex: none;
    padding: var(--d2-s2) var(--d2-s3);
    border-bottom: 1px solid var(--d2-border);
    background: var(--d2-surface);
  }
  .line {
    display: flex;
    align-items: center;
    gap: var(--d2-s1);
    color: var(--d2-text-2);
  }
  .line .d2-input {
    flex: 0 1 22rem;
    min-width: 0;
    margin-left: var(--d2-s1);
  }
  .n {
    min-width: 5.5rem;
    padding: 0 var(--d2-s1);
    font-size: var(--d2-fs-sm);
    white-space: nowrap;
  }
  .places {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--d2-s2);
    margin-top: var(--d2-s2);
    font-size: var(--d2-fs-sm);
  }
  .nm {
    max-width: 14rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  :global(::highlight(d2-find)) {
    background-color: rgb(255 213 0 / 0.45);
  }
  :global(::highlight(d2-find-now)) {
    background-color: rgb(255 130 0 / 0.6);
  }
</style>
