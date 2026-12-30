// Modular home page (docs/DESIGN2-ENTWIRREN.md §4): components, default, reading/writing the selection per user
// (ui_settings `paperrust.home.widgets` = [{ id, on }] in order). Pure functions (Vitest, home.test.ts).

export const HOME_KEY = 'paperrust.home.widgets'

export type WidgetId = 'ask' | 'deadlines' | 'inbox' | 'recent' | 'views' | 'year' | 'stats' | 'filetypes' | 'upload' | 'ai'
/** Display of "Documents by file type"; not stored = bars */
export type ChartKind = 'bar' | 'donut'
export interface WidgetEntry {
  id: WidgetId
  on: boolean
  chart?: ChartKind
}

/** All components in default order */
export const WIDGET_IDS: WidgetId[] = ['ask', 'inbox', 'deadlines', 'recent', 'views', 'year', 'stats', 'filetypes', 'upload', 'ai']
/** Default for new users (+ "Question to the archive" and "AI suggestions" when AI is on) */
const DEFAULT_ON: WidgetId[] = ['inbox', 'deadlines', 'recent', 'views', 'filetypes']
/** Components across the full width */
export const WIDE: WidgetId[] = ['ask', 'year']

const isId = (v: unknown): v is WidgetId => typeof v === 'string' && (WIDGET_IDS as string[]).includes(v)

export function defaultWidgets(aiOn: boolean): WidgetEntry[] {
  return WIDGET_IDS.map((id) => ({ id, on: id === 'ask' || id === 'ai' ? aiOn : DEFAULT_ON.includes(id) }))
}

/**
 * Read the stored value. Nothing stored (or unreadable) → default. Unknown and duplicate entries are
 * dropped; components that did not exist at save time are appended switched off. Also a plain list of
 * IDs (= switched-on components) is understood.
 */
export function normalizeWidgets(raw: unknown, aiOn: boolean): WidgetEntry[] {
  if (!Array.isArray(raw)) return defaultWidgets(aiOn)
  const out: WidgetEntry[] = []
  for (const x of raw) {
    const id = typeof x === 'string' ? x : x && typeof x === 'object' ? (x as any).id : null
    if (!isId(id) || out.some((e) => e.id === id)) continue
    const e: WidgetEntry = { id, on: typeof x === 'string' ? true : (x as any).on !== false }
    if (id === 'filetypes' && (x as any).chart === 'donut') e.chart = 'donut'
    out.push(e)
  }
  for (const id of WIDGET_IDS) if (!out.some((e) => e.id === id)) out.push({ id, on: false })
  return out
}

/** Visible is what is switched on and available ("Question to the archive" and "AI suggestions" only with AI) */
export function available(id: WidgetId, aiOn: boolean): boolean {
  return (id !== 'ask' && id !== 'ai') || aiOn
}
export function visibleWidgets(list: WidgetEntry[], aiOn: boolean): WidgetId[] {
  return list.filter((e) => e.on && available(e.id, aiOn)).map((e) => e.id)
}

/** Move entry `index` by `delta` (clamped at the edges); new list */
export function moveWidget(list: WidgetEntry[], index: number, delta: number): WidgetEntry[] {
  return moveWidgetTo(list, index, index + delta)
}
export function moveWidgetTo(list: WidgetEntry[], from: number, to: number): WidgetEntry[] {
  const out = [...list]
  if (from < 0 || from >= out.length) return out
  const t = Math.max(0, Math.min(out.length - 1, to))
  const [e] = out.splice(from, 1)
  out.splice(t, 0, e)
  return out
}

/** Drop on the home page: put `id` directly before/after `target` in the full list (hidden entries keep their place) */
export function moveWidgetBeside(list: WidgetEntry[], id: WidgetId, target: WidgetId, after: boolean): WidgetEntry[] {
  const e = list.find((x) => x.id === id)
  if (!e || id === target || !list.some((x) => x.id === target)) return list
  const out = list.filter((x) => x.id !== id)
  out.splice(out.findIndex((x) => x.id === target) + (after ? 1 : 0), 0, e)
  return out
}

export interface CellBox {
  id: WidgetId
  left: number
  right: number
  top: number
  bottom: number
}
/**
 * Drop position for a point anywhere on the home page, also in gaps and empty space: the closest row, in it the
 * closest component. Below everything → at the end. Full-width components: upper/lower half, otherwise left/right.
 */
export function dropTarget(boxes: CellBox[], x: number, y: number, gridWidth: number): { id: WidgetId; after: boolean } | null {
  if (!boxes.length) return null
  if (y > Math.max(...boxes.map((b) => b.bottom))) return { id: boxes[boxes.length - 1].id, after: true }
  const dist = (v: number, a: number, b: number) => Math.max(a - v, v - b, 0)
  const near = [...boxes].sort((a, b) => dist(y, a.top, a.bottom) - dist(y, b.top, b.bottom) || dist(x, a.left, a.right) - dist(x, b.left, b.right))[0]
  const full = near.right - near.left > gridWidth * 0.9
  return { id: near.id, after: full ? y > (near.top + near.bottom) / 2 : x > (near.left + near.right) / 2 }
}

export function toggleWidget(list: WidgetEntry[], id: WidgetId, on: boolean): WidgetEntry[] {
  return list.map((e) => (e.id === id ? { ...e, on } : e))
}

export const chartOf = (list: WidgetEntry[], id: WidgetId): ChartKind => list.find((e) => e.id === id)?.chart ?? 'bar'
export function setChart(list: WidgetEntry[], id: WidgetId, chart: ChartKind): WidgetEntry[] {
  return list.map((e) => (e.id === id ? { ...e, chart } : e))
}

/** Storage form (only id/on and a chart that is not the default, order) */
export function serializeWidgets(list: WidgetEntry[]): WidgetEntry[] {
  return list.map(({ id, on, chart }) => (chart === 'donut' ? { id, on, chart } : { id, on }))
}

/** Saved views with "On the home page" (same keys as the classic dashboard) */
export const VIEWS_VISIBLE_KEY = 'general-settings:saved-views:dashboard-views-visible-ids'
export const VIEWS_SORT_KEY = 'general-settings:saved-views:dashboard-views-sort-order'

/** SavedViewService.dashboardViews: visible views, sorted by setting, rest appended */
export function homeViews<T extends { id: number }>(views: T[], visibleIds: unknown, sortOrder: unknown): T[] {
  const visible = Array.isArray(visibleIds) ? (visibleIds as unknown[]).map(Number) : []
  const shown = views.filter((v) => visible.includes(v.id))
  const sorted = Array.isArray(sortOrder) ? (sortOrder as unknown[]).map(Number) : []
  const head = sorted.map((id) => shown.find((v) => v.id === id)).filter((v): v is T => !!v)
  return [...head, ...shown.filter((v) => !head.includes(v))]
}
