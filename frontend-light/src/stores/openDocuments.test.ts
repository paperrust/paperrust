// Open documents (classic UI): PR-284 (entries belong to one account, extracted text is not kept in the tab
// storage) and PR-285 (a late refresh error only ever touches the requested document).
import { describe, expect, it, vi } from 'vitest'

const getDocument = vi.fn((..._a: unknown[]): Promise<unknown> => Promise.resolve({}))
vi.mock('../api/client', () => ({ api: { getDocument: (...a: unknown[]) => getDocument(...a) } }))
const showError = vi.fn()
vi.mock('./toasts.svelte', () => ({ toastService: { showError: (...a: unknown[]) => showError(...a) } }))
vi.mock('../components/common/confirm-dialog/ConfirmDialog.svelte', () => ({ default: {} }))
vi.mock('../lib/modal.svelte', () => ({ modals: { open: vi.fn() } }))

const { OpenDocumentsState } = await import('./openDocuments.svelte')
const { OPEN_DOCUMENTS_KEY, OPEN_DOCUMENTS_USER_KEY } = await import('./account-storage')

function mem(init: Record<string, string> = {}) {
  const m = new Map(Object.entries(init))
  return { getItem: (k: string) => m.get(k) ?? null, setItem: (k: string, v: string) => void m.set(k, v), removeItem: (k: string) => void m.delete(k), m } as unknown as Storage & { m: Map<string, string> }
}
const doc = (id: number, extra: Record<string, unknown> = {}) => ({ id, title: `d${id}`, tags: [], content: `text ${id}`, ...extra }) as any
const flush = () => new Promise((r) => setTimeout(r, 0))

describe('account binding (PR-284)', () => {
  it('does not read the storage before the user is known, and not for another user', () => {
    const s = mem({ [OPEN_DOCUMENTS_KEY]: JSON.stringify([doc(1, { title: 'payslip' })]), [OPEN_DOCUMENTS_USER_KEY]: '7' })
    const st = new OpenDocumentsState(s)
    expect(st.documents).toEqual([])
    st.bind(8)
    expect(st.documents).toEqual([])
    expect(s.m.has(OPEN_DOCUMENTS_KEY)).toBe(false)
  })
  it('restores the entries of the same user', () => {
    const s = mem({ [OPEN_DOCUMENTS_KEY]: JSON.stringify([doc(1)]), [OPEN_DOCUMENTS_USER_KEY]: '7' })
    const st = new OpenDocumentsState(s)
    st.bind(7)
    expect(st.documents.map((d) => d.id)).toEqual([1])
  })
  it('drops a restored entry the user may no longer read (403), keeps the others', async () => {
    const s = mem({ [OPEN_DOCUMENTS_KEY]: JSON.stringify([doc(1), doc(2)]), [OPEN_DOCUMENTS_USER_KEY]: '7' })
    getDocument.mockImplementationOnce(() => Promise.reject(Object.assign(new Error('forbidden'), { status: 403 })))
    const st = new OpenDocumentsState(s)
    st.bind(7)
    await flush()
    expect(st.documents.map((d) => d.id)).toEqual([2])
    expect(s.m.get(OPEN_DOCUMENTS_KEY)).not.toContain('"id":1')
  })
  it('does not persist the extracted text unless it carries an unsaved edit', async () => {
    const s = mem()
    const st = new OpenDocumentsState(s)
    st.bind(7)
    await st.openDocument(doc(1))
    await st.openDocument(doc(2))
    st.setDirty(doc(2), true, { content: 'edited' })
    const stored = JSON.parse(s.m.get(OPEN_DOCUMENTS_KEY)!)
    expect(stored.find((d: any) => d.id === 1).content).toBeUndefined()
    expect(stored.find((d: any) => d.id === 2).content).toBe('text 2')
    expect(st.getOpenDocument(1)?.content).toBe('text 1') // still available in memory
  })
})

describe('refreshDocument error (PR-285)', () => {
  it('a transient error keeps every entry, also when the list changed meanwhile, and reports the failure', async () => {
    const st = new OpenDocumentsState(mem())
    st.bind(7)
    await st.openDocument(doc(1))
    st.setDirty(doc(1), true, { title: 'x' })
    let fail!: (e: unknown) => void
    getDocument.mockReturnValueOnce(new Promise((_, rej) => (fail = rej)))
    showError.mockReset()
    st.refreshDocument(1)
    await st.openDocument(doc(2)) // shifts the position of document 1
    fail(Object.assign(new Error('offline'), { status: 503 }))
    await flush()
    expect(st.documents.map((d) => d.id)).toEqual([2, 1])
    expect(st.isDirty({ id: 1 })).toBe(true)
    expect(showError).toHaveBeenCalledTimes(1)
  })
  it('a deleted document (404) removes exactly that entry', async () => {
    const st = new OpenDocumentsState(mem())
    st.bind(7)
    await st.openDocument(doc(1))
    let fail!: (e: unknown) => void
    getDocument.mockReturnValueOnce(new Promise((_, rej) => (fail = rej)))
    st.refreshDocument(1)
    await st.openDocument(doc(2))
    await st.openDocument(doc(3))
    fail(Object.assign(new Error('gone'), { status: 404 }))
    await flush()
    expect(st.documents.map((d) => d.id)).toEqual([3, 2])
  })
})
