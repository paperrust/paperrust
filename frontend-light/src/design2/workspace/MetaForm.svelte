<!-- Edit metadata directly with autosave (docs/DESIGN2.md §4.3): every change is saved debounced
     (changed fields only) – via API v2 with If-Match if UUID/rev of the document are determined, otherwise v1 PATCH.
     Status visible; errors with "Retry", conflict (412) with "Reload". -->
<script lang="ts">
  import { onDestroy } from 'svelte'
  import { untrack } from 'svelte'
  import { t } from '../../lib/i18n'
  import { api } from '../../api/client'
  import type { Document, DocumentSuggestions } from '../../api/v1'
  import { data } from '../../stores/data.svelte'
  import { session, SETTINGS_KEYS } from '../../stores/settings.svelte'
  import { Autosaver, type SaveState } from '../lib/autosave'
  import { ws } from '../stores/workspace.svelte'
  import { docTabs } from '../stores/doctabs.svelte'
  import { Conflict, idMaps, patchV2, resolveDoc, toV2Patch, v2WriteUnsupported, type IdMaps, type V2Ref } from '../api/v2docs'
  import ObjectPicker from '../components/ObjectPicker.svelte'
  import { openCreateObject } from './pdf-actions'
  import Icon from '../components/Icon.svelte'
  import Suggest from './Suggest.svelte'
  import DocLinks from './DocLinks.svelte'
  import { openSuggestions } from '../lib/suggest'
  import Visibility from '../components/Visibility.svelte'
  import { canChangeVisibility, type VisibilityValue } from '../lib/visibility'
  import { folders } from '../stores/folders.svelte'
  import { folderOptions, moveDocuments } from '../api/folders'
  import { toastService } from '../../stores/toasts.svelte'

  let { doc, onsaved, onreload }: { doc: Document; onsaved: (d: Document) => void; onreload?: () => void } = $props()

  // v2 with If-Match (fallback v1): determine UUID/rev once per document
  let v2ref: V2Ref | null = null
  let v2maps: IdMaps | null = null
  let via = $state<'v1' | 'v2' | ''>('')
  let conflict = $state(false)

  let saveState = $state<SaveState>('idle')
  let errorText = $state('')
  const readonly = $derived(doc.user_can_change === false || !session.can('change', 'document'))
  // local values (immediately visible, independent of the server state while saving)
  let title = $state('')
  let created = $state('')
  let asn = $state('')
  let cfs = $state<{ field: number; value: unknown }[]>([])
  let docId = 0
  $effect.pre(() => {
    if (doc.id !== docId) {
      docId = doc.id
      title = doc.title
      created = (doc.created ?? '').slice(0, 10)
      asn = doc.archive_serial_number != null ? String(doc.archive_serial_number) : ''
      cfs = (doc.custom_fields ?? []).map((c) => ({ ...c }))
      v2ref = null
      const my = doc.id
      Promise.all([resolveDoc(doc), idMaps()]).then(([r, m]) => {
        if (my !== docId) return
        v2ref = r
        v2maps = m
      })
    }
  })

  // Suggestions of the server (matching rules, what it learned from other documents, dates in the text); without them
  // the form simply shows none. By themselves only for the inbox (user setting), else with the button: a document that is
  // already filed does not need them
  let suggestions = $state<DocumentSuggestions | null>(null)
  async function loadSuggestions(quiet = false) {
    const my = doc.id
    try {
      const s = await api.getSuggestions(my)
      if (my === doc.id) suggestions = s
    } catch (e) {
      if (!quiet) toastService.showError(t('detail.error_retrieving_suggestions'), e)
    }
  }
  $effect(() => {
    void doc.id
    untrack(() => {
      suggestions = null
      if (!readonly && session.get(SETTINGS_KEYS.DOCUMENT_EDITING_AUTO_SUGGEST) && doc.tags.some((id) => data.tags.get(id)?.is_inbox_tag)) void loadSuggestions(true)
    })
  })
  const sug = $derived(
    openSuggestions(suggestions, { ...doc, created }, {
      tags: (id) => data.tags.has(id),
      correspondents: (id) => data.correspondents.has(id),
      document_types: (id) => data.documentTypes.has(id),
      storage_paths: (id) => data.storagePaths.has(id),
    }),
  )
  const named = (ids: number[], m: Map<number, { name: string }>) => ids.map((id) => ({ key: id, label: m.get(id)!.name }))
  const day = new Intl.DateTimeFormat(undefined, { year: 'numeric', month: 'short', day: 'numeric' })
  function accept(field: 'correspondent' | 'document_type' | 'storage_path', v: number) {
    onsaved({ ...doc, [field]: v })
    saver.change(field, v, true)
  }

  // Folder view: folder field (own endpoint, not part of the autosave patch)
  $effect(() => {
    if (folders.enabled) folders.ensure()
  })
  const folderOpts = $derived(folderOptions(folders.items, (f) => f.user_can_change || f.id === doc.folder))
  let movingFolder = $state(false)
  async function setFolder(v: number | null) {
    movingFolder = true
    try {
      await moveDocuments([doc.id], v)
      onsaved({ ...doc, folder: v })
      void folders.refresh()
      if (ws.ctx.kind === 'folder') void ws.reload()
    } catch (e) {
      toastService.showError(t('m.folders.could_not_move'), e)
    } finally {
      movingFolder = false
    }
  }

  async function save(patch: Record<string, unknown>): Promise<Document> {
    const vp = v2ref && v2maps ? toV2Patch(patch, v2maps) : null
    if (v2ref && vp) {
      try {
        v2ref = { ...v2ref, rev: await patchV2(v2ref, vp) }
        via = 'v2'
        return api.getDocument(docId)
      } catch (e) {
        // no v2 writes here (e.g. paperless-ngx behind the desktop app) → v1 for this document
        if (!v2WriteUnsupported(e)) throw e
        v2ref = null
      }
    }
    via = 'v1'
    const d = await api.patchDocument({ id: docId, ...patch })
    // v1 has increased the rev → determine again for later v2 writes
    if (v2ref) v2ref = await resolveDoc(d)
    return d
  }

  const saver = new Autosaver<Document>({
    save,
    onState: (s, e: any) => {
      saveState = s
      conflict = s === 'error' && e instanceof Conflict
      errorText = s !== 'error' ? '' : conflict ? t('m.workspace.document_changed_elsewhere_in') : describe(e)
    },
    onSaved: (d) => {
      if (d?.id === docId) onsaved(d)
      ws.patchLocal(d)
      if (d?.id) docTabs.setTitle(d.id, d.title)
    },
  })
  function describe(e: any): string {
    const b = e?.body
    if (b && typeof b === 'object') return Object.entries(b).map(([k, v]) => `${k}: ${Array.isArray(v) ? v.join(' ') : typeof v === 'object' ? JSON.stringify(v) : v}`).join('; ')
    return e?.message ?? String(e)
  }
  // Document switch/close: send open changes immediately
  let prevId = 0
  $effect(() => {
    const id = doc.id
    if (prevId && prevId !== id) saver.flush()
    prevId = id
  })
  onDestroy(() => {
    // nobody sees the state of this form any more: try once more after an error, then say so
    const name = title
    const last = saver.state === 'error' ? saver.retry() : saver.flush()
    docTabs.trackSave(
      docId,
      last.then(() => {
        if (saver.state === 'error') toastService.showError(`${t('m.workspace.not_saved')}: ${name}`, saver.lastError)
      }),
    )
  })
  export const flush = () => saver.flush()

  const opts = (m: Map<number, { id: number; name: string; color?: string }>) => [...m.values()].map((o) => ({ id: o.id, name: o.name, color: o.color })).sort((a, b) => a.name.localeCompare(b.name))
  const one = (v: number | null) => (v === null || v === undefined ? [] : [v])

  function setCf(i: number, value: unknown, immediate = false) {
    cfs = cfs.map((c, j) => (j === i ? { ...c, value } : c))
    saver.change('custom_fields', cfs.map((c) => ({ field: c.field, value: c.value })), immediate)
  }
  function addCf(id: number | null) {
    if (id === null || cfs.some((c) => c.field === id)) return
    cfs = [...cfs, { field: id, value: null }]
    saver.change('custom_fields', cfs.map((c) => ({ field: c.field, value: c.value })), true)
  }
  function removeCf(i: number) {
    cfs = cfs.filter((_, j) => j !== i)
    saver.change('custom_fields', cfs.map((c) => ({ field: c.field, value: c.value })), true)
  }
  const cfDef = (id: number) => data.customFields.find((f) => f.id === id)
  // "Visible to" (DESIGN2-ENTWIRREN §3): owner + set_permissions, only superuser/owner/without owner (upstream)
  const visEditable = $derived(canChangeVisibility(doc.owner, session.data?.user))
  function setVisibility(v: VisibilityValue) {
    onsaved({ ...doc, owner: v.owner, permissions: v.set_permissions })
    saver.change('owner', v.owner, true)
    saver.change('set_permissions', v.set_permissions, true)
  }
  const status = $derived(
    saveState === 'saving' || saveState === 'pending' ? t('m.workspace.saving') : saveState === 'saved' ? t('m.workspace.saved') : saveState === 'error' ? t('m.workspace.not_saved') : '',
  )
</script>

<form class="meta" onsubmit={(e) => (e.preventDefault(), saver.flush())} aria-describedby="d2-save-state" id="d2-meta">
  <div class="status" id="d2-save-state" role="status" aria-live="polite" data-state={saveState} data-via={via}>
    {#if saveState === 'saved'}<Icon name="check-circle" />{:else if saveState === 'error'}<Icon name="exclamation-triangle" />{:else if saveState === 'saving' || saveState === 'pending'}<span class="spin" aria-hidden="true"></span>{/if}
    <span>{status}</span>
    {#if saveState === 'error'}
      <span class="errtxt">{errorText}</span>
      {#if conflict && onreload}
        <button type="button" class="d2-btn sm" id="d2-save-reload" onclick={() => { saver.reset(); onreload?.() }}>{t('common.reload')}</button>
      {:else}
        <button type="button" class="d2-btn sm" onclick={() => saver.retry()}>{t('common.retry')}</button>
      {/if}
    {/if}
    {#if readonly}<span class="d2-muted"><Icon name="shield-check" /> {t('m.workspace.read_only')}</span>
    {:else if !suggestions}<button type="button" class="d2-btn sm suggest" id="d2-suggest" onclick={() => loadSuggestions()}><Icon name="magic" />{t('ui.suggest')}</button>
    {:else if !Object.values(sug).some((x) => x.length)}<span class="suggest d2-muted">{t('ui.no_novel_suggestions')}</span>{/if}
  </div>

  <label class="f">
    <span class="d2-label">{t('common.title')}</span>
    <input class="d2-input" id="d2-field-title" value={title} disabled={readonly} required
      oninput={(e) => { title = e.currentTarget.value; if (title.trim()) saver.change('title', title) }}
      onblur={() => saver.flush()} />
  </label>
  <div class="two">
    <label class="f">
      <span class="d2-label">{t('common.date_created')}</span>
      <input class="d2-input" type="date" id="d2-field-created" value={created} disabled={readonly}
        onchange={(e) => { created = e.currentTarget.value; if (created) saver.change('created', created, true) }} />
    </label>
    <label class="f">
      <span class="d2-label">{t('common.archive_serial_number')}</span>
      <input class="d2-input" type="number" min="0" id="d2-field-asn" value={asn} disabled={readonly}
        oninput={(e) => { asn = e.currentTarget.value; saver.change('archive_serial_number', asn === '' ? null : +asn) }}
        onblur={() => saver.flush()} />
    </label>
  </div>
  {#if sug.dates.length}
    <Suggest field={t('common.date_created')} items={sug.dates.map((d) => ({ key: d, label: day.format(new Date(d + 'T00:00:00')) }))} onpick={(d) => { created = d; saver.change('created', d, true) }} />
  {/if}
  <div class="f">
    <span class="d2-label" id="d2-l-corr">{t('common.correspondent')}</span>
    <ObjectPicker label={t('common.correspondent')} id="d2-field-correspondent" options={opts(data.correspondents)} selected={one(doc.correspondent)} placeholder={t('common.not_assigned')} disabled={readonly}
      oncreate={readonly || !session.can('add', 'correspondent') ? undefined : (n) => openCreateObject('correspondent', n, (v) => { onsaved({ ...doc, correspondent: v }); saver.change('correspondent', v, true) })}
      onchange={(n) => { const v = (n[0] as number | undefined) ?? null; onsaved({ ...doc, correspondent: v }); saver.change('correspondent', v, true) }} />
    <Suggest field={t('common.correspondent')} items={named(sug.correspondents, data.correspondents)} onpick={(v) => accept('correspondent', v)} />
  </div>
  <div class="f">
    <span class="d2-label">{t('common.document_type')}</span>
    <ObjectPicker label={t('common.document_type')} id="d2-field-document_type" options={opts(data.documentTypes)} selected={one(doc.document_type)} placeholder={t('common.not_assigned')} disabled={readonly}
      oncreate={readonly || !session.can('add', 'documenttype') ? undefined : (n) => openCreateObject('document_type', n, (v) => { onsaved({ ...doc, document_type: v }); saver.change('document_type', v, true) })}
      onchange={(n) => { const v = (n[0] as number | undefined) ?? null; onsaved({ ...doc, document_type: v }); saver.change('document_type', v, true) }} />
    <Suggest field={t('common.document_type')} items={named(sug.document_types, data.documentTypes)} onpick={(v) => accept('document_type', v)} />
  </div>
  <div class="f">
    <span class="d2-label">{t('common.storage_path')}</span>
    <ObjectPicker label={t('common.storage_path')} id="d2-field-storage_path" options={opts(data.storagePaths)} selected={one(doc.storage_path)} placeholder={t('common.default')} disabled={readonly}
      oncreate={readonly || !session.can('add', 'storagepath') ? undefined : (n) => openCreateObject('storage_path', n, (v) => { onsaved({ ...doc, storage_path: v }); saver.change('storage_path', v, true) })}
      onchange={(n) => { const v = (n[0] as number | undefined) ?? null; onsaved({ ...doc, storage_path: v }); saver.change('storage_path', v, true) }} />
    <Suggest field={t('common.storage_path')} items={named(sug.storage_paths, data.storagePaths)} onpick={(v) => accept('storage_path', v)} />
  </div>
  {#if folders.enabled}
    <div class="f">
      <span class="d2-label">{t('m.folders.folder')}</span>
      <ObjectPicker label={t('m.folders.folder')} id="d2-field-folder" allowNone noneLabel={t('m.folders.unsorted')} options={folderOpts} selected={doc.folder != null ? [doc.folder] : []} placeholder={t('m.folders.unsorted')} disabled={readonly || movingFolder}
        onchange={(n) => void setFolder((n[0] as number | null | undefined) ?? null)} />
    </div>
  {/if}
  <div class="f">
    <span class="d2-label">{t('common.tags')}</span>
    <ObjectPicker label={t('common.tags')} id="d2-field-tags" multi options={opts(data.tags)} selected={doc.tags} placeholder={t('m.workspace.no_tags')} disabled={readonly}
      oncreate={readonly || !session.can('add', 'tag') ? undefined : (n) => openCreateObject('tag', n, (v) => { const tags = [...doc.tags.filter((x) => x !== v), v]; onsaved({ ...doc, tags }); saver.change('tags', tags, true) })}
      onchange={(n) => { const v = n.filter((x): x is number => x !== null); onsaved({ ...doc, tags: v }); saver.change('tags', v, true) }} />
    {#if doc.tags.length}
      <div class="tagrow">
        {#each doc.tags as id (id)}
          {@const tag = data.tags.get(id)}
          <span class="d2-chip" style:background={tag?.color} style:color={tag?.text_color}>{tag?.name ?? '#' + id}
            {#if !readonly}<button type="button" class="x" aria-label={t('common.remove', { PH: tag?.name ?? id })} onclick={() => { const v = doc.tags.filter((x) => x !== id); onsaved({ ...doc, tags: v }); saver.change('tags', v, true) }}><Icon name="x-lg" /></button>{/if}
          </span>
        {/each}
      </div>
    {/if}
    <Suggest field={t('common.tags')} items={named(sug.tags, data.tags)} onpick={(v) => { const tags = [...doc.tags, v]; onsaved({ ...doc, tags }); saver.change('tags', tags, true) }} />
  </div>

  <div class="f">
    <span class="d2-label" id="d2-l-visibility">{t('m.visibility.label')}</span>
    <Visibility id="d2-field-visibility" owner={doc.owner} permissions={doc.permissions} disabled={readonly || !visEditable} onchange={setVisibility} />
    {#if !readonly && !visEditable}<span class="d2-muted vis-ro">{t('m.visibility.owner_only')}</span>{/if}
  </div>

  {#if data.customFields.length}
    <h3 class="sec">{t('common.custom_fields')}</h3>
    {#each cfs as c, i (c.field)}
      {@const def = cfDef(c.field)}
      <div class="f cf">
        <span class="d2-label">{def?.name ?? '#' + c.field}</span>
        <div class="cfrow">
          {#if def?.data_type === 'boolean'}
            <label class="d2-check"><input type="checkbox" checked={!!c.value} disabled={readonly} onchange={(e) => setCf(i, e.currentTarget.checked, true)} />{c.value ? t('common.yes') : t('common.no')}</label>
          {:else if def?.data_type === 'date'}
            <input class="d2-input" type="date" value={(c.value as string) ?? ''} disabled={readonly} aria-label={def.name} onchange={(e) => setCf(i, e.currentTarget.value || null, true)} />
          {:else if def?.data_type === 'integer' || def?.data_type === 'float'}
            <input class="d2-input" type="number" step={def.data_type === 'float' ? 'any' : '1'} value={(c.value as number) ?? ''} disabled={readonly} aria-label={def.name} oninput={(e) => setCf(i, e.currentTarget.value === '' ? null : +e.currentTarget.value)} onblur={() => saver.flush()} />
          {:else if def?.data_type === 'select'}
            <select class="d2-select" value={(c.value as string) ?? ''} disabled={readonly} aria-label={def.name} onchange={(e) => setCf(i, e.currentTarget.value || null, true)}>
              <option value="">–</option>
              {#each def.extra_data?.select_options ?? [] as o (o.id)}<option value={o.id}>{o.label}</option>{/each}
            </select>
          {:else if def?.data_type === 'documentlink'}
            <DocLinks label={def.name} self={doc.id} ids={Array.isArray(c.value) ? (c.value as number[]) : []} disabled={readonly} onchange={(ids) => setCf(i, ids, true)} />
          {:else if def?.data_type === 'longtext'}
            <textarea class="d2-textarea" value={(c.value as string) ?? ''} disabled={readonly} aria-label={def.name} oninput={(e) => setCf(i, e.currentTarget.value)} onblur={() => saver.flush()}></textarea>
          {:else}
            <input class="d2-input" type={def?.data_type === 'url' ? 'url' : 'text'} value={(c.value as string) ?? ''} disabled={readonly} aria-label={def?.name ?? ''} placeholder={def?.data_type === 'monetary' ? 'EUR0.00' : ''} oninput={(e) => setCf(i, e.currentTarget.value)} onblur={() => saver.flush()} />
          {/if}
          {#if !readonly}<button type="button" class="d2-btn ghost sm icon" aria-label={t('common.remove', { PH: def?.name ?? '' })} title={t('common.remove', { PH: def?.name ?? '' })} onclick={() => removeCf(i)}><Icon name="x-lg" /></button>{/if}
        </div>
      </div>
    {/each}
    {#if !readonly}
      <ObjectPicker label={t('common.add_field')} variant="chip" icon="plus-circle" options={data.customFields.filter((f) => !cfs.some((c) => c.field === f.id)).map((f) => ({ id: f.id, name: f.name }))} selected={[]} onchange={(_, id) => addCf(id)} />
    {/if}
  {/if}
</form>

<style>
  .meta {
    display: flex;
    flex-direction: column;
    gap: var(--d2-s3);
    padding: var(--d2-s4);
  }
  .status {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    min-height: 22px;
    color: var(--d2-text-3);
    font-size: var(--d2-fs-sm);
  }
  .status[data-state='saved'] {
    color: var(--d2-ok);
  }
  .status[data-state='error'] {
    color: var(--d2-danger);
  }
  .suggest {
    margin-left: auto;
  }
  .errtxt {
    flex-basis: 100%;
    font-size: var(--d2-fs-xs);
  }
  .spin {
    width: 12px;
    height: 12px;
    border: 2px solid var(--d2-border-strong);
    border-top-color: var(--d2-accent);
    border-radius: 50%;
    animation: spin 0.8s linear infinite;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  .f {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .two {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: var(--d2-s3);
  }
  .tagrow {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    margin-top: 6px;
  }
  .x {
    display: inline-flex;
    padding: 0;
    border: 0;
    background: none;
    color: inherit;
    font-size: 9px;
    cursor: pointer;
  }
  .sec {
    margin-top: var(--d2-s2);
    font-size: var(--d2-fs-md);
  }
  .vis-ro {
    font-size: var(--d2-fs-xs);
  }
  .cfrow {
    display: flex;
    align-items: center;
    gap: 4px;
  }
</style>
