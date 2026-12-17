// PR-284 / PR-086: data stored in the browser belongs to one account and is never handed to another one.
import { describe, expect, it } from 'vitest'
import { claimOpenDocuments, clearAccountStorage, CURRENT_VIEW_CONFIG, OPEN_DOCUMENTS_KEY, OPEN_DOCUMENTS_USER_KEY, readListConfig } from './account-storage'

function mem(init: Record<string, string> = {}) {
  const m = new Map(Object.entries(init))
  return { getItem: (k: string) => m.get(k) ?? null, setItem: (k: string, v: string) => void m.set(k, v), removeItem: (k: string) => void m.delete(k), m }
}

describe('claimOpenDocuments', () => {
  it('keeps the entries of the same user', () => {
    const s = mem({ [OPEN_DOCUMENTS_KEY]: '[{"id":1,"title":"mine"}]', [OPEN_DOCUMENTS_USER_KEY]: '7' })
    expect(claimOpenDocuments(7, s)).toBe(true)
    expect(s.m.get(OPEN_DOCUMENTS_KEY)).toContain('mine')
  })
  it('drops the entries of another user and claims the tab', () => {
    const s = mem({ [OPEN_DOCUMENTS_KEY]: '[{"id":1,"title":"secret"}]', [OPEN_DOCUMENTS_USER_KEY]: '7' })
    expect(claimOpenDocuments(8, s)).toBe(false)
    expect(s.m.has(OPEN_DOCUMENTS_KEY)).toBe(false)
    expect(s.m.get(OPEN_DOCUMENTS_USER_KEY)).toBe('8')
  })
  it('drops entries without an owner (written before the binding existed) and for an unknown user', () => {
    const s = mem({ [OPEN_DOCUMENTS_KEY]: '[{"id":1}]' })
    expect(claimOpenDocuments(7, s)).toBe(false)
    expect(s.m.has(OPEN_DOCUMENTS_KEY)).toBe(false)
    const u = mem({ [OPEN_DOCUMENTS_KEY]: '[{"id":1}]', [OPEN_DOCUMENTS_USER_KEY]: '7' })
    expect(claimOpenDocuments(null, u)).toBe(false)
    expect(u.m.size).toBe(0)
  })
})

describe('readListConfig', () => {
  const cfg = (user: unknown) => JSON.stringify({ user, collectionSize: 42, filterRules: [{ rule_type: 20, value: 'salary' }] })
  it('returns the state of the same user', () => {
    const s = mem({ [CURRENT_VIEW_CONFIG]: cfg(7) })
    expect(readListConfig(7, s).filterRules).toEqual([{ rule_type: 20, value: 'salary' }])
  })
  it('removes the state of another user, of nobody, and broken data', () => {
    const cases: [string, number | null][] = [
      [cfg(7), 8],
      [cfg(undefined), 7],
      [cfg(7), null],
      ['{not json', 7],
      ['[1]', 7],
    ]
    for (const [stored, user] of cases) {
      const s = mem({ [CURRENT_VIEW_CONFIG]: stored })
      expect(readListConfig(user, s)).toEqual({})
      expect(s.m.has(CURRENT_VIEW_CONFIG)).toBe(false)
    }
  })
})

describe('clearAccountStorage', () => {
  it('removes everything of the account on logout', () => {
    const tab = mem({ [OPEN_DOCUMENTS_KEY]: '[]', [OPEN_DOCUMENTS_USER_KEY]: '7', other: 'x' })
    const local = mem({ [CURRENT_VIEW_CONFIG]: '{}', keep: 'y' })
    clearAccountStorage(tab, local)
    expect([...tab.m.keys()]).toEqual(['other'])
    expect([...local.m.keys()]).toEqual(['keep'])
  })
})
