// Workspace (concept A, docs/DESIGN2.md §4): list context from the route, continuous loading (v1 list like
// the classic UI), selection, active document. Filter rules/URL parameters = classic logic.
import { api } from '../../api/client'
import { queryString, type Document } from '../../api/v1'
import { t } from '../../lib/i18n'
import { toastService } from '../../stores/toasts.svelte'
import type { FilterRule } from '../../lib/filter-rules'
import { queryParamsFromFilterRules } from '../../lib/query-params'
import { router } from '../../router.svelte'
import { data } from '../../stores/data.svelte'
import { clearMoreLike, getMoreLike, isTextSearch, moreLikeRules } from '../lib/filter-extra'
import { clearIdSelection, INBOX_RULES, queryFromState, stateFromQuery, type ListState } from '../lib/filters'
import { folderParams, folderRoute, parseFolderRoute, type FolderKey } from '../api/folders'
import { clickSelect } from '../lib/folder-dnd'
import { stepTab } from '../lib/doctabs'
import { docTabs } from './doctabs.svelte'

export const PAGE_SIZE = 50

export interface Ctx {
  kind: 'documents' | 'inbox' | 'view' | 'folder'
  viewId: number | null
  activeId: number | null
  /** folder view: folder id or "unsorted" */
  folder?: FolderKey
}

/** Route → context: documents[/:id[/section]], inbox[/:id], view/:vid[/:id] */
export function parseRoute(path: string): Ctx | null {
  let m = /^documents(?:\/(\d+)(?:\/[a-z]+)?)?$/.exec(path)
  if (m) return { kind: 'documents', viewId: null, activeId: m[1] ? +m[1] : null }
  m = /^inbox(?:\/(\d+))?$/.exec(path)
  if (m) return { kind: 'inbox', viewId: null, activeId: m[1] ? +m[1] : null }
  m = /^view\/(\d+)(?:\/(\d+))?$/.exec(path)
  if (m) return { kind: 'view', viewId: +m[1], activeId: m[2] ? +m[2] : null }
  const f = parseFolderRoute(path)
  if (f) return { kind: 'folder', viewId: null, activeId: f.activeId, folder: f.key }
  return null
}

/** Path of the context with active document */
export function ctxPath(c: Pick<Ctx, 'kind' | 'viewId' | 'folder'>, id: number | null): string {
  if (c.kind === 'folder') return folderRoute(c.folder ?? 'unsorted', id)
  const base = c.kind === 'view' ? `view/${c.viewId}` : c.kind
  return id ? `${base}/${id}` : base
}

/** Query the way sync() sees it after the address was read back (the order and notation of rules can change) */
const asRead = (query: string) => queryFromState(stateFromQuery(query))

class WorkspaceState {
  ctx = $state<Ctx>({ kind: 'documents', viewId: null, activeId: null })
  /** Rules of the filter bar (without the base rule of the context) */
  state = $state<ListState>({ rules: [], sortField: 'created', sortReverse: true })
  docs = $state<Document[]>([])
  total = $state<number | null>(null)
  allIds = $state<number[]>([])
  loading = $state(false)
  error = $state<string | null>(null)
  page = 1
  selected = $state<number[]>([])
  /** Start of a shift-click range (list and tiles) */
  anchor: number | null = null
  focusIndex = $state(0)
  /** Mobile: list or document visible */
  /** Saved view whose filter is being changed: "Save" can then update it. Ends as soon as another list is opened. */
  private origin = $state<{ viewId: number; query: string } | null>(null)
  private key = ''
  private seq = 0

  get hasMore() {
    return this.total !== null && this.docs.length < this.total
  }

  /** Identifies the list context (route, filter, sort): changes whenever another list is shown */
  get contextKey() {
    return this.key
  }

  /** The open saved view, or the one whose filter is being changed */
  get viewId(): number | null {
    return this.ctx.kind === 'view' ? this.ctx.viewId : (this.origin?.viewId ?? null)
  }

  /** Filter parameters of the current list (shared by the page requests and the "select all" id request) */
  private listParams() {
    return { ...queryParamsFromFilterRules(this.effectiveRules()), ...(this.ctx.kind === 'folder' ? folderParams(this.ctx.folder ?? 'unsorted') : {}) }
  }

  /** Base rules of the context (inbox, saved view) */
  baseRules(): FilterRule[] {
    if (this.ctx.kind === 'inbox') return INBOX_RULES
    if (this.ctx.kind === 'view') {
      const v = data.savedViews.find((x) => x.id === this.ctx.viewId)
      return (v?.filter_rules as FilterRule[]) ?? []
    }
    return []
  }

  effectiveRules(): FilterRule[] {
    return [...this.baseRules(), ...this.state.rules]
  }

  /** Rules a saved view of the current list gets (without a temporary selection of documents) */
  rulesToSave(): FilterRule[] {
    return clearIdSelection(this.effectiveRules())
  }

  title(): string {
    if (this.ctx.kind === 'view') return data.savedViews.find((x) => x.id === this.ctx.viewId)?.name ?? ''
    return ''
  }

  /** Route/query → state; reloads when the list context changes */
  sync(path: string, query: string) {
    const c = parseRoute(path)
    if (!c) return
    const s = stateFromQuery(query)
    if (c.kind === 'view' && !/[?&]sort=/.test(query)) {
      const v = data.savedViews.find((x) => x.id === c.viewId)
      if (v?.sort_field) {
        s.sortField = v.sort_field
        s.sortReverse = v.sort_reverse
      }
    }
    // Base rule of the inbox is not in the query
    if (c.kind === 'inbox') s.rules = s.rules.filter((r) => !INBOX_RULES.some((b) => b.rule_type === r.rule_type))
    if (this.origin && (c.kind !== 'documents' || queryFromState(s) !== this.origin.query)) this.origin = null
    this.ctx = c
    if (c.activeId) docTabs.ensure(c.activeId, this.titleOf(c.activeId))
    this.state = s
    const key = `${c.kind}:${c.viewId}:${c.folder ?? ''}:${queryFromState(s)}:${c.kind === 'view' ? data.savedViews.length : ''}`
    if (key !== this.key) {
      this.key = key
      this.selected = []
      this.anchor = null
      this.reload()
    }
  }

  /** Change filter/sort → URL (context stays; filters changed in a view → All documents) */
  apply(next: Partial<ListState>) {
    const s = { ...this.state, ...next }
    // a text search and "similar to" cannot be combined: the one just added wins
    if (getMoreLike(s.rules) && s.rules.some(isTextSearch)) s.rules = clearMoreLike(s.rules)
    if (s.sortField === 'score' && !this.hasRelevance(s.rules)) Object.assign(s, { sortField: 'created', sortReverse: true })
    if (this.ctx.kind === 'view') {
      const query = queryFromState({ ...s, rules: [...this.baseRules(), ...s.rules] })
      this.origin = { viewId: this.ctx.viewId!, query: asRead(query) }
      router.navigate('documents' + query)
      return
    }
    if (this.origin) this.origin = { ...this.origin, query: asRead(queryFromState(s)) }
    router.navigate(ctxPath(this.ctx, null) + queryFromState(s), true)
  }

  /** Hits have a relevance (sort field "score") */
  hasRelevance(rules = this.effectiveRules()): boolean {
    return getMoreLike(rules) !== null || rules.some(isTextSearch)
  }

  /** Documents similar to this one, best first */
  similar(id: number) {
    router.navigate('documents' + queryFromState({ rules: moreLikeRules(id), sortField: 'score', sortReverse: true }))
  }

  async reload() {
    this.page = 1
    this.docs = []
    this.total = null
    this.allIds = []
    this.focusIndex = 0
    await this.fetch(1)
  }

  async loadMore() {
    if (this.loading || !this.hasMore) return
    await this.fetch(this.page + 1)
  }

  /** `page` only becomes the current page once it has arrived: after a failed request the next attempt asks for it again */
  private async fetch(page: number): Promise<void> {
    const my = ++this.seq
    this.loading = true
    this.error = null
    try {
      const r = await api.listDocuments({
        page,
        pageSize: PAGE_SIZE,
        sortField: this.state.sortField,
        sortReverse: this.state.sortReverse,
        extra: this.listParams(),
      })
      if (my !== this.seq) return
      this.page = page
      this.docs = page === 1 ? r.results : [...this.docs, ...r.results.filter((d) => !this.docs.some((x) => x.id === d.id))]
      this.total = r.count
      this.allIds = r.all ?? []
    } catch (e: any) {
      if (my !== this.seq) return
      // Page out of range (e.g. after deleting): back to the start
      if (e?.status === 404 && page > 1) return this.fetch(1)
      this.error = e?.message ?? String(e)
    } finally {
      if (my === this.seq) this.loading = false
    }
  }

  /** Update document in the list (after autosave) */
  patchLocal(doc: Partial<Document> & { id: number }) {
    this.docs = this.docs.map((d) => (d.id === doc.id ? { ...d, ...doc } : d))
  }

  /** Same change for several documents of the list (e.g. folder after a move) */
  patchMany(ids: number[], patch: Partial<Document>) {
    this.docs = this.docs.map((d) => (ids.includes(d.id) ? { ...d, ...patch } : d))
  }

  removeLocal(ids: number[]) {
    this.docs = this.docs.filter((d) => !ids.includes(d.id))
    this.allIds = this.allIds.filter((i) => !ids.includes(i))
    if (this.total !== null) this.total = Math.max(0, this.total - ids.length)
    this.selected = this.selected.filter((i) => !ids.includes(i))
  }

  private titleOf(id: number) {
    return this.docs.find((d) => d.id === id)?.title ?? ''
  }

  /** Open a document in its own tab; null = back to the list, the tabs stay */
  open(id: number | null, replace = false) {
    if (id) docTabs.open(id, this.titleOf(id))
    this.show(id, replace)
  }

  /** Pass through the list (j/k, next after deleting): all these documents share one preview tab */
  browse(id: number) {
    docTabs.open(id, this.titleOf(id), true)
    this.show(id, true)
  }

  /** Close the tab of a document; if it is shown, the neighbouring tab takes over (or the list) */
  close(id: number) {
    const next = docTabs.close(id)
    if (this.ctx.activeId === id) this.show(next, true)
  }

  /** Close several tabs; if the shown document is among them, `keep` is shown instead */
  closeMany(ids: number[], keep: number | null) {
    docTabs.remove(ids)
    if (this.ctx.activeId && ids.includes(this.ctx.activeId)) this.show(keep, true)
  }

  stepTab(d: 1 | -1) {
    const id = stepTab(docTabs.tabs, this.ctx.activeId, d)
    if (id) this.show(id)
  }

  /** Switch to a document without changing its tab */
  show(id: number | null, replace = false) {
    router.navigate(ctxPath(this.ctx, id) + router.query, replace)
  }

  /** Click on a document (list or tiles): plain = open, ctrl/cmd = toggle, shift = range from the last click */
  click(id: number, mods: { shift?: boolean; ctrl?: boolean }) {
    const r = clickSelect({ selected: this.selected, anchor: this.anchor }, this.docs.map((d) => d.id), id, mods)
    this.anchor = r.anchor
    if (r.selected !== this.selected) this.selected = r.selected
    if (r.open) this.open(id)
  }

  toggle(id: number) {
    this.selected = this.selected.includes(id) ? this.selected.filter((x) => x !== id) : [...this.selected, id]
    this.anchor = id
  }

  /**
   * Select every hit of the current filter, not only the pages loaded so far. API version 10 no longer sends the
   * `all` id list with a page, so the ids are asked for separately (like the classic list: fields=id). If that
   * request fails nothing is selected – a partial selection under a "select all N" label would be wrong.
   */
  async selectAll() {
    if (this.allIds.length) {
      this.selected = [...this.allIds]
      return
    }
    if (!this.hasMore) {
      this.selected = this.docs.map((d) => d.id)
      return
    }
    const key = this.key
    try {
      const r = await api.get<{ results: { id: number }[] }>(
        `/api/documents/${queryString({ page: 1, page_size: 100000, ordering: (this.state.sortReverse ? '-' : '') + this.state.sortField, fields: 'id', ...this.listParams() })}`,
      )
      if (key !== this.key) return
      this.selected = r.results.map((d) => d.id)
    } catch (e) {
      if (key === this.key) toastService.showError(t('common.error_while_loading_documents'), e)
    }
  }

  clearSelection() {
    this.selected = []
  }
}

export const ws = new WorkspaceState()
