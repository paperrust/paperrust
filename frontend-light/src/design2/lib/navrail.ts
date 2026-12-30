// Sidebar: collapsed to the icon rail by the user, width set by dragging, groups opened.
// Stored per browser; storage may be missing or throw (private mode, blocked site data) – then the defaults apply.

export const NAV_COLLAPSED_KEY = 'paperrust.design2.navCollapsed'
export const NAV_WIDTH_KEY = 'paperrust.design2.navWidth'
export const NAV_FIT_KEY = 'paperrust.design2.navFit'
/** + id of the group (lib/nav-sections.ts) with a capital letter, e.g. …navAttributes */
export const navGroupKey = (id: string) => `paperrust.design2.nav${id[0].toUpperCase()}${id.slice(1)}`

/** Width of the sidebar in px (default = --d2-nav-w in tokens.css). Until the user drags it, it is as wide as the labels of
 *  the language need, from `default` to `fitMax`; what is still too long wraps. */
export const NAV_WIDTH = { min: 160, default: 200, fitMax: 280, max: 360 } as const

/** What an entry shows, with the widths of its texts in px */
export interface NavEntryWidth {
  label: number
  count?: number
  /** entry inside a group */
  child?: boolean
  /** group: arrow at the end */
  arrow?: boolean
}

/** Width at which every entry fits on one line (paddings, icon and gaps as in components/Nav.svelte, plus the scroll bar) */
export function fitNavWidth(entries: NavEntryWidth[]): number {
  const need = entries.map((e) => 74 + Math.ceil(e.label) + (e.count ? 12 + Math.ceil(e.count) : 0) + (e.child ? 21 : 0) + (e.arrow ? 24 : 0))
  return Math.min(NAV_WIDTH.fitMax, Math.max(NAV_WIDTH.default, ...need))
}

type Store = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>

function defaultStore(): Store | null {
  try {
    return typeof localStorage !== 'undefined' ? localStorage : null
  } catch {
    return null
  }
}

function readFlag(key: string, store: Store | null): boolean {
  try {
    return store?.getItem(key) === '1'
  } catch {
    return false
  }
}
function writeFlag(key: string, on: boolean, store: Store | null): void {
  try {
    if (on) store?.setItem(key, '1')
    else store?.removeItem(key)
  } catch {}
}

export const readNavCollapsed = (store: Store | null = defaultStore()) => readFlag(NAV_COLLAPSED_KEY, store)
export const writeNavCollapsed = (collapsed: boolean, store: Store | null = defaultStore()) => writeFlag(NAV_COLLAPSED_KEY, collapsed, store)
export const readGroupOpen = (id: string, store: Store | null = defaultStore()) => readFlag(navGroupKey(id), store)
export const writeGroupOpen = (id: string, open: boolean, store: Store | null = defaultStore()) => writeFlag(navGroupKey(id), open, store)

/** Whole px within the limits; anything that is not a number = default */
export function clampNavWidth(w: number): number {
  if (!Number.isFinite(w)) return NAV_WIDTH.default
  return Math.min(NAV_WIDTH.max, Math.max(NAV_WIDTH.min, Math.round(w)))
}

function readWidth(key: string, store: Store | null): number | null {
  try {
    const w = parseInt(store?.getItem(key) ?? '', 10)
    return Number.isFinite(w) ? clampNavWidth(w) : null
  } catch {
    return null
  }
}
function writeWidth(key: string, w: number | null, store: Store | null): void {
  try {
    if (w === null) store?.removeItem(key)
    else store?.setItem(key, String(w))
  } catch {}
}

/** Width the user dragged; null = fitted to the labels */
export const readNavWidth = (store: Store | null = defaultStore()) => readWidth(NAV_WIDTH_KEY, store)
export const writeNavWidth = (w: number | null, store: Store | null = defaultStore()) => writeWidth(NAV_WIDTH_KEY, w, store)
/** Last fitted width, so that the next start does not jump */
export const readNavFit = (store: Store | null = defaultStore()) => readWidth(NAV_FIT_KEY, store) ?? NAV_WIDTH.default
export const writeNavFit = (w: number, store: Store | null = defaultStore()) => writeWidth(NAV_FIT_KEY, w === NAV_WIDTH.default ? null : w, store)

/** Sidebar shown as icon rail: tablet width (unless opened there for now), or collapsed by the user;
 *  never on the phone (drawer) */
export function isRail(mobile: boolean, compact: boolean, collapsed: boolean, compactOpen = false): boolean {
  return !mobile && (compact ? !compactOpen : collapsed)
}
