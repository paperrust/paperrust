import { describe, expect, it, vi } from 'vitest'
import { MAX_TABS, neighbour, openTab, parseTabs, stepTab, tabsToClose, type DocTab } from './doctabs'

const get = vi.fn((..._a: unknown[]): Promise<unknown> => Promise.reject(new Error('offline')))
vi.mock('../../api/client', () => ({ api: { get: (...a: unknown[]) => get(...a) } }))
const { DocTabsState } = await import('../stores/doctabs.svelte')
const { DOC_TABS_KEY, OPEN_DOCUMENTS_USER_KEY } = await import('../../stores/account-storage')

const T = (...ids: number[]): DocTab[] => ids.map((id) => ({ id, title: `d${id}` }))
const ids = (t: DocTab[]) => t.map((x) => x.id)
function mem(init: Record<string, string> = {}) {
  const m = new Map(Object.entries(init))
  return { getItem: (k: string) => m.get(k) ?? null, setItem: (k: string, v: string) => void m.set(k, v), removeItem: (k: string) => void m.delete(k), m } as unknown as Storage & { m: Map<string, string> }
}
const flush = () => new Promise((r) => setTimeout(r, 0))

describe('openTab', () => {
  it('adds a tab at the end, an open document keeps its tab', () => {
    const t = openTab(T(1, 2), 3, 'd3')
    expect(ids(t)).toEqual([1, 2, 3])
    expect(openTab(t, 1)).toBe(t)
  })
  it('passing through reuses one preview tab and never replaces a lasting one', () => {
    let t = openTab(T(1), 2, 'd2', true)
    t = openTab(t, 3, 'd3', true)
    expect(t).toEqual([{ id: 1, title: 'd1' }, { id: 3, title: 'd3', preview: true }])
    expect(ids(openTab(t, 1, '', true))).toEqual([1, 3])
  })
  it('opening the preview document keeps it', () => {
    let t = openTab(openTab([], 1, 'd1', true), 1)
    expect(t).toEqual([{ id: 1, title: 'd1' }])
    t = openTab(t, 2, 'd2', true)
    expect(ids(t)).toEqual([1, 2])
  })
  it('drops the oldest beyond the limit', () => {
    const t = openTab(T(...Array.from({ length: MAX_TABS }, (_, i) => i + 1)), 99)
    expect(t.length).toBe(MAX_TABS)
    expect(t[0].id).toBe(2)
    expect(t.at(-1)!.id).toBe(99)
  })
})

describe('neighbour and stepTab', () => {
  it('right, then left, then none', () => {
    expect(neighbour(T(1, 2, 3), 2)).toBe(3)
    expect(neighbour(T(1, 2, 3), 3)).toBe(2)
    expect(neighbour(T(1), 1)).toBeNull()
  })
  it('goes around the ends', () => {
    expect(stepTab(T(1, 2, 3), 3, 1)).toBe(1)
    expect(stepTab(T(1, 2, 3), 1, -1)).toBe(3)
    expect(stepTab(T(1, 2, 3), null, -1)).toBe(3)
    expect(stepTab([], null, 1)).toBeNull()
  })
})

it('tabsToClose: left, right, others, nothing for an unknown tab', () => {
  const t = T(1, 2, 3, 4)
  expect(tabsToClose(t, 3, 'left')).toEqual([1, 2])
  expect(tabsToClose(t, 3, 'right')).toEqual([4])
  expect(tabsToClose(t, 3, 'others')).toEqual([1, 2, 4])
  expect(tabsToClose(t, 1, 'left')).toEqual([])
  expect(tabsToClose(t, 4, 'right')).toEqual([])
  expect(tabsToClose(t, 9, 'others')).toEqual([])
})

it('parseTabs drops broken and duplicate entries', () => {
  expect(parseTabs('{no')).toEqual([])
  expect(parseTabs('{}')).toEqual([])
  expect(parseTabs('[null,{"id":"1"},{"id":2,"title":"a","preview":true},{"id":2,"title":"b"},{"id":3}]')).toEqual([{ id: 2, title: 'a', preview: true }, { id: 3, title: '' }])
})

describe('DocTabsState', () => {
  const stored = (user: string) => mem({ [DOC_TABS_KEY]: JSON.stringify(T(1, 2)), [OPEN_DOCUMENTS_USER_KEY]: user })
  it('restores the tabs of the same user only', () => {
    const mine = new DocTabsState(stored('7'))
    mine.bind(7)
    expect(ids(mine.tabs)).toEqual([1, 2])
    const s = stored('7')
    const other = new DocTabsState(s)
    other.bind(8)
    expect(other.tabs).toEqual([])
    expect(s.m.has(DOC_TABS_KEY)).toBe(false)
  })
  it('drops documents the server no longer returns and updates titles', async () => {
    get.mockResolvedValueOnce({ results: [{ id: 2, title: 'renamed' }] })
    const s = stored('7')
    const st = new DocTabsState(s)
    st.bind(7)
    st.open(5, 'new meanwhile')
    await flush()
    expect(st.tabs).toEqual([{ id: 2, title: 'renamed' }, { id: 5, title: 'new meanwhile' }])
    expect(s.m.get(DOC_TABS_KEY)).toContain('renamed')
  })
  it('stores nothing before the user is known', () => {
    const s = mem()
    const st = new DocTabsState(s)
    st.open(1, 'x')
    expect(s.m.size).toBe(0)
  })
  it('forgets the remembered view with the tab', () => {
    const st = new DocTabsState(mem())
    st.open(1)
    st.view(1).page = 4
    expect(st.view(1).page).toBe(4)
    expect(st.close(1)).toBeNull()
    st.open(1)
    expect(st.view(1).page).toBeUndefined()
  })
  it('loading waits for changes still being sent', async () => {
    const st = new DocTabsState(mem())
    let done!: () => void
    st.trackSave(1, new Promise<void>((r) => (done = r)))
    let loaded = false
    const p = st.saved(1).then(() => (loaded = true))
    await flush()
    expect(loaded).toBe(false)
    done()
    await p
    await st.saved(1)
    expect(loaded).toBe(true)
  })
})
