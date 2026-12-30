// Vitest: sidebar collapsed by the user (lib/navrail.ts)
import { describe, expect, it } from 'vitest'
import { clampNavWidth, fitNavWidth, isRail, NAV_COLLAPSED_KEY, NAV_WIDTH, NAV_WIDTH_KEY, readGroupOpen, readNavCollapsed, readNavFit, readNavWidth, writeGroupOpen, writeNavCollapsed, writeNavFit, writeNavWidth } from './navrail'

function mem() {
  const m = new Map<string, string>()
  return {
    getItem: (k: string) => m.get(k) ?? null,
    setItem: (k: string, v: string) => void m.set(k, v),
    removeItem: (k: string) => void m.delete(k),
    m,
  }
}
const fail = () => {
  throw new Error('denied')
}

describe('Seitenleiste einklappen', () => {
  it('pro Browser gespeichert, Standard ausgeklappt', () => {
    const s = mem()
    expect(readNavCollapsed(s)).toBe(false)
    writeNavCollapsed(true, s)
    expect(s.m.get(NAV_COLLAPSED_KEY)).toBe('1')
    expect(readNavCollapsed(s)).toBe(true)
    writeNavCollapsed(false, s)
    expect(s.m.has(NAV_COLLAPSED_KEY)).toBe(false)
    expect(readNavCollapsed(s)).toBe(false)
  })
  it('Speicher fehlt oder wirft: kein Fehler, ausgeklappt', () => {
    const bad = { getItem: fail, setItem: fail, removeItem: fail }
    expect(readNavCollapsed(bad)).toBe(false)
    expect(() => writeNavCollapsed(true, bad)).not.toThrow()
    expect(readNavCollapsed(null)).toBe(false)
  })
  it('Leiste: Tablet-Breite oder eingeklappt, nie auf dem Telefon', () => {
    expect(isRail(false, false, false)).toBe(false)
    expect(isRail(false, false, true)).toBe(true)
    expect(isRail(false, true, false)).toBe(true)
    expect(isRail(true, true, true)).toBe(false)
    // Tablet: opened for now, independent of the stored choice for wide windows
    expect(isRail(false, true, true, true)).toBe(false)
    expect(isRail(false, false, true, true)).toBe(true)
  })
})

describe('Sidebar width and groups', () => {
  it('width: none of its own, limits, stored per browser', () => {
    const s = mem()
    expect(readNavWidth(s)).toBeNull()
    writeNavWidth(260, s)
    expect(readNavWidth(s)).toBe(260)
    s.setItem(NAV_WIDTH_KEY, '9999')
    expect(readNavWidth(s)).toBe(NAV_WIDTH.max)
    s.setItem(NAV_WIDTH_KEY, 'x')
    expect(readNavWidth(s)).toBeNull()
    writeNavWidth(null, s)
    expect(s.m.has(NAV_WIDTH_KEY)).toBe(false)
    expect(clampNavWidth(10)).toBe(NAV_WIDTH.min)
  })
  it('fits the labels: never narrower than the default, limited, remembered', () => {
    expect(fitNavWidth([])).toBe(NAV_WIDTH.default)
    expect(fitNavWidth([{ label: 80, count: 30 }])).toBe(NAV_WIDTH.default)
    expect(fitNavWidth([{ label: 80 }, { label: 129.5, child: true }])).toBe(225)
    expect(fitNavWidth([{ label: 500 }])).toBe(NAV_WIDTH.fitMax)
    const s = mem()
    expect(readNavFit(s)).toBe(NAV_WIDTH.default)
    writeNavFit(225, s)
    expect(readNavFit(s)).toBe(225)
    writeNavFit(NAV_WIDTH.default, s)
    expect(s.m.size).toBe(0)
  })
  it('groups closed by default, stored separately; broken storage never throws', () => {
    const s = mem()
    expect(readGroupOpen('attributes', s)).toBe(false)
    writeGroupOpen('attributes', true, s)
    expect(readGroupOpen('attributes', s)).toBe(true)
    expect(readGroupOpen('system', s)).toBe(false)
    const bad = { getItem: fail, setItem: fail, removeItem: fail }
    expect(readGroupOpen('attributes', bad)).toBe(false)
    expect(readNavWidth(bad)).toBeNull()
    expect(readNavFit(bad)).toBe(NAV_WIDTH.default)
    expect(() => writeNavWidth(300, bad)).not.toThrow()
  })
})
