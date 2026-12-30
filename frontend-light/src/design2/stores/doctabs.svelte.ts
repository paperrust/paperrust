// Open document tabs of the workspace. The list (id and title only) lives in the sessionStorage of this browser tab
// and belongs to one account; what is remembered per document (view, note draft) stays in memory.
import { api } from '../../api/client'
import { queryString } from '../../api/v1'
import { claimOpenDocuments, DOC_TABS_KEY } from '../../stores/account-storage'
import { neighbour, openTab, parseTabs, type DocTab } from '../lib/doctabs'

/** What a document gets back when its tab is shown again */
export interface TabView {
  tab?: string
  page?: number
  note?: string
  noteFormat?: string
  /** corrected texts not saved yet, by version (0 = without versions) */
  drafts?: Record<number, string>
}

export class DocTabsState {
  tabs = $state.raw<DocTab[]>([])
  private views = new Map<number, TabView>()
  /** Changes still being sent for a document that is no longer shown: loading it again waits for them */
  private saving = new Map<number, Promise<void>>()
  /** Nothing is stored before the user is known */
  private bound = false

  constructor(private storage: Storage | null = typeof sessionStorage !== 'undefined' ? sessionStorage : null) {}

  /** Once the user is known (main.ts): restore this account's tabs, those of another account are removed */
  bind(userId: number | null | undefined) {
    const mine = claimOpenDocuments(userId, this.storage)
    this.bound = userId != null
    this.tabs = mine ? parseTabs(this.storage?.getItem(DOC_TABS_KEY)) : []
    this.views.clear()
    if (this.tabs.length) void this.verify()
  }

  /** Documents that are gone or no longer permitted lose their tab, titles are brought up to date */
  private async verify() {
    const asked = this.tabs.map((x) => x.id)
    try {
      const r = await api.get<{ results: { id: number; title: string }[] }>(`/api/documents/${queryString({ id__in: asked.join(','), page: 1, page_size: asked.length, fields: 'id,title' })}`)
      const titles = new Map(r.results.map((d) => [d.id, d.title]))
      this.set(this.tabs.filter((x) => !asked.includes(x.id) || titles.has(x.id)).map((x) => ({ ...x, title: titles.get(x.id) ?? x.title })))
    } catch {
      // offline or similar: keep the tabs, opening one reports its own error
    }
  }

  private set(tabs: DocTab[]) {
    if (tabs === this.tabs) return
    this.tabs = tabs
    for (const id of this.views.keys()) if (!tabs.some((x) => x.id === id)) this.views.delete(id)
    if (!this.bound) return
    try {
      this.storage?.setItem(DOC_TABS_KEY, JSON.stringify(tabs))
    } catch {
      // storage full or blocked: the tabs still work until the page is reloaded
    }
  }

  open(id: number, title = '', preview = false) {
    this.set(openTab(this.tabs, id, title, preview))
  }

  /** The document of the address always has a tab (link, reload, browser back) */
  ensure(id: number, title = '') {
    if (!this.tabs.some((x) => x.id === id)) this.open(id, title)
  }

  setTitle(id: number, title: string) {
    if (this.tabs.some((x) => x.id === id && x.title !== title)) this.set(this.tabs.map((x) => (x.id === id ? { ...x, title } : x)))
  }

  /** Close a tab; returns the document to show instead */
  close(id: number): number | null {
    const next = neighbour(this.tabs, id)
    this.remove([id])
    return next
  }

  remove(ids: number[]) {
    if (this.tabs.some((x) => ids.includes(x.id))) this.set(this.tabs.filter((x) => !ids.includes(x.id)))
  }

  view(id: number): TabView {
    let v = this.views.get(id)
    if (!v) this.views.set(id, (v = {}))
    return v
  }

  trackSave(id: number, p: Promise<void>) {
    this.saving.set(id, p)
    void p.finally(() => this.saving.get(id) === p && this.saving.delete(id))
  }

  saved(id: number): Promise<void> {
    return this.saving.get(id) ?? Promise.resolve()
  }
}

export const docTabs = new DocTabsState()
