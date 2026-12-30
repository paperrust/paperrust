// Open documents as tabs (docs/DESIGN2.md §4.3a). Pure logic; state and storage: stores/doctabs.svelte.ts.
export interface DocTab {
  id: number
  title: string
  /** Passing through with j/k: this one tab is reused until the document is opened on purpose */
  preview?: boolean
}

/** Beyond this the oldest tab gives way */
export const MAX_TABS = 30

/**
 * Tabs after opening document `id`. An open document keeps its tab. `preview` reuses the one preview tab instead of
 * adding another; opening the same document normally turns it into a lasting tab.
 */
export function openTab(tabs: DocTab[], id: number, title = '', preview = false): DocTab[] {
  const open = tabs.find((x) => x.id === id)
  if (open) return open.preview && !preview ? tabs.map((x) => (x.id === id ? { id, title: x.title } : x)) : tabs
  const tab: DocTab = preview ? { id, title, preview } : { id, title }
  if (preview && tabs.some((x) => x.preview)) return tabs.map((x) => (x.preview ? tab : x))
  return [...tabs, tab].slice(-MAX_TABS)
}

/** Document to show once `id` is closed: the tab to the right, otherwise to the left, otherwise none */
export function neighbour(tabs: DocTab[], id: number): number | null {
  const i = tabs.findIndex((x) => x.id === id)
  if (i < 0) return tabs.at(-1)?.id ?? null
  return (tabs[i + 1] ?? tabs[i - 1])?.id ?? null
}

/** Tabs to close from the menu of tab `id` */
export function tabsToClose(tabs: DocTab[], id: number, which: 'left' | 'right' | 'others'): number[] {
  const i = tabs.findIndex((x) => x.id === id)
  if (i < 0) return []
  return tabs.filter((_, j) => (which === 'others' ? j !== i : which === 'left' ? j < i : j > i)).map((x) => x.id)
}

/** Next (1) or previous (-1) tab, around the ends; without an active one the first or last */
export function stepTab(tabs: DocTab[], active: number | null, d: 1 | -1): number | null {
  if (!tabs.length) return null
  const i = tabs.findIndex((x) => x.id === active)
  if (i < 0) return tabs.at(d > 0 ? 0 : -1)!.id
  return tabs[(i + d + tabs.length) % tabs.length].id
}

/** Stored tabs; anything unreadable is dropped */
export function parseTabs(raw: string | null | undefined): DocTab[] {
  try {
    const v = JSON.parse(raw ?? '[]')
    if (!Array.isArray(v)) return []
    const seen = new Set<number>()
    return v
      .filter((x) => x && Number.isInteger(x.id) && x.id > 0 && !seen.has(x.id) && seen.add(x.id))
      .map((x) => ({ id: x.id, title: typeof x.title === 'string' ? x.title : '', ...(x.preview === true ? { preview: true } : {}) }))
      .slice(-MAX_TABS)
  } catch {
    return []
  }
}
