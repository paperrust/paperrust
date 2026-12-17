// Workspace list store: PR-083 ("select all" covers every hit, not only loaded pages) and PR-085 (a failed page
// request must not skip that page). The API client is replaced by a recorder.
import { beforeEach, describe, expect, it, vi } from 'vitest'

const listDocuments = vi.fn()
const get = vi.fn()
vi.mock('../../api/client', () => ({ api: { listDocuments: (...a: unknown[]) => listDocuments(...a), get: (...a: unknown[]) => get(...a) } }))
const showError = vi.fn()
vi.mock('../../stores/toasts.svelte', () => ({ toastService: { showError: (...a: unknown[]) => showError(...a) } }))

const { ws, PAGE_SIZE } = await import('./workspace.svelte')

const TOTAL = 120
const page = (n: number) => ({
  count: TOTAL,
  next: null,
  previous: null,
  results: Array.from({ length: Math.min(PAGE_SIZE, TOTAL - (n - 1) * PAGE_SIZE) }, (_, i) => ({ id: (n - 1) * PAGE_SIZE + i + 1, title: '', tags: [] })),
})

beforeEach(async () => {
  listDocuments.mockReset()
  get.mockReset()
  showError.mockReset()
  listDocuments.mockImplementation((o: { page: number }) => Promise.resolve(page(o.page)))
  ws.selected = []
  await ws.reload()
})

describe('loadMore after a failed request (PR-085)', () => {
  it('asks for the same page again and leaves no gap', async () => {
    listDocuments.mockImplementationOnce(() => Promise.reject(Object.assign(new Error('offline'), { status: 503 })))
    await ws.loadMore()
    expect(ws.error).toBe('offline')
    expect(ws.docs.length).toBe(PAGE_SIZE)
    await ws.loadMore()
    await ws.loadMore()
    expect(listDocuments.mock.calls.map((c) => c[0].page)).toEqual([1, 2, 2, 3])
    expect(ws.docs.map((d) => d.id)).toEqual(Array.from({ length: TOTAL }, (_, i) => i + 1))
    expect(ws.hasMore).toBe(false)
  })
  it('a page beyond the end (404) goes back to the first page', async () => {
    listDocuments.mockImplementationOnce(() => Promise.reject(Object.assign(new Error('nf'), { status: 404 })))
    await ws.loadMore()
    expect(listDocuments.mock.calls.map((c) => c[0].page)).toEqual([1, 2, 1])
    expect(ws.error).toBeNull()
    expect(ws.docs.length).toBe(PAGE_SIZE)
  })
})

describe('selectAll (PR-083)', () => {
  it('selects all hits of the filter although only one page is loaded', async () => {
    get.mockResolvedValue({ results: Array.from({ length: TOTAL }, (_, i) => ({ id: i + 1 })) })
    expect(ws.docs.length).toBe(PAGE_SIZE)
    await ws.selectAll()
    expect(ws.selected.length).toBe(TOTAL)
    expect(ws.selected.length).toBe(ws.total)
    const url = get.mock.calls[0][0] as string
    expect(url).toContain('/api/documents/?')
    expect(url).toContain('fields=id')
    expect(url).toContain('page_size=100000')
  })
  it('selects nothing (and reports it) if the ids cannot be loaded', async () => {
    get.mockRejectedValue(new Error('offline'))
    await ws.selectAll()
    expect(ws.selected).toEqual([])
    expect(showError).toHaveBeenCalledTimes(1)
  })
  it('needs no extra request when everything is loaded or the server sent the id list', async () => {
    await ws.loadMore()
    await ws.loadMore()
    await ws.selectAll()
    expect(get).not.toHaveBeenCalled()
    expect(ws.selected.length).toBe(TOTAL)
  })
})

describe('removeLocal with fixed ids (PR-084)', () => {
  it('removes exactly the given ids, whatever is selected now', () => {
    ws.selected = [3, 4]
    ws.removeLocal([1, 2])
    expect(ws.docs.some((d) => d.id === 1 || d.id === 2)).toBe(false)
    expect(ws.docs.some((d) => d.id === 3)).toBe(true)
    expect(ws.selected).toEqual([3, 4])
    expect(ws.total).toBe(TOTAL - 2)
  })
})
