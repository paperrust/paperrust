// Vitest: icons of the PaperRust design (docs/DESIGN2-ENTWIRREN.md §7 – "no wrong icons").
import { describe, expect, it } from 'vitest'
import { classicIcon, ico, icoSize, iconNames, SYMBOL } from './icons'
import { applyDensity, densityOf } from './theme'
import manageHost from '../manage/ManageHost.svelte?raw'
import sections from '../manage/sections.ts?raw'
import settingsHost from '../settings/SettingsHost.svelte?raw'

const SRC: Record<string, string> = { 'manage/ManageHost.svelte': manageHost, 'manage/sections.ts': sections, 'settings/SettingsHost.svelte': settingsHost }
const src = (rel: string) => SRC[rel]

describe('Symbole', () => {
  it('jede Bedeutung hat ein vorhandenes Symbol', () => {
    const names = new Set(iconNames())
    const missing = Object.entries(SYMBOL).filter(([, n]) => !names.has(n))
    expect(missing).toEqual([])
    for (const n of Object.values(SYMBOL)) expect(ico(n)).toMatch(/^<svg [^>]*aria-hidden="true"[^>]*><./)
  })
  it('jeder fest geschriebene Name im PaperRust-Design hat ein Symbol', () => {
    const names = new Set(iconNames())
    const files = import.meta.glob<string>(['../**/*.{svelte,ts}', '!../**/*.test.ts'], { query: '?raw', import: 'default', eager: true })
    const missing = Object.entries(files).flatMap(([f, s]) => [...s.matchAll(/(?:<Icon name="|\bicon(?:: |=)['"])([a-z0-9-]+)['"]/g)].map((m) => m[1]).filter((n) => !names.has(n)).map((n) => `${f}: ${n}`))
    expect(missing).toEqual([])
  })
  it('klassische Bausteine: Lucide nur in diesem Design, Marken bleiben', async () => {
    const { icon, setIconSource } = await import('../../components/common/bootstrap-icon/icon')
    expect(icon('trash')).toContain('bi-trash')
    setIconSource(classicIcon)
    try {
      expect(icon('trash')).toContain('class="lucide" width="18" height="18"')
      expect(icon('trash', '1em', '1em')).toContain('width="1em" height="1em"')
      expect(classicIcon('google')).toBe('')
    } finally {
      setIconSource(undefined)
    }
    expect(icon('trash')).toContain('bi-trash')
  })
  it('große Symbole behalten ihre Größe, übliche sind 18 px', () => {
    expect(['1rem', '1.125rem', '1.2rem', '0.75rem', '2rem', undefined].map(icoSize)).toEqual(['18px', '18px', '18px', '0.75rem', '2rem', undefined])
  })
  it('kein Symbol steht für zwei Bedeutungen', () => {
    const seen = new Map<string, string>()
    const dup: string[] = []
    for (const [k, n] of Object.entries(SYMBOL)) {
      if (seen.has(n)) dup.push(`${n}: ${seen.get(n)} + ${k}`)
      seen.set(n, k)
    }
    expect(dup).toEqual([])
  })
  it('feste Zuordnungen laut Bauplan', () => {
    expect(SYMBOL.storagePath).toBe('folder')
    expect(SYMBOL.correspondent).toBe('person')
    expect(SYMBOL.workflow).toBe('diagram-3')
    expect(SYMBOL.mail).toBe('envelope')
    expect(SYMBOL.trash).toBe('trash')
    expect(SYMBOL.documentType).not.toBe(SYMBOL.asnLabels)
    expect([SYMBOL.documentType, SYMBOL.asnLabels]).not.toContain('hash')
  })
  it('Verwaltung und Einstellungen: nur bekannte Symbole, kein „#“, kein KI-Glitzer', () => {
    const names = new Set(iconNames())
    for (const f of ['manage/ManageHost.svelte', 'manage/sections.ts', 'settings/SettingsHost.svelte']) {
      const s = src(f)
      const used = [...s.matchAll(/(?:name=|icon: ?)['"]([a-z0-9-]+)['"]/g)].map((m) => m[1]).filter((n) => !n.startsWith('d2-'))
      expect(used.filter((n) => !names.has(n)), f).toEqual([])
      expect(used, f).not.toContain('hash')
      expect(used, f).not.toContain('stars')
    }
  })
})

describe('Dichte', () => {
  it('Standard normal, nur „compact“ ist kompakt', () => {
    expect(densityOf(undefined)).toBe('normal')
    expect(densityOf({})).toBe('normal')
    expect(densityOf({ paperrust: { density: 'compact' } })).toBe('compact')
    expect(densityOf({ paperrust: { density: 'riesig' } })).toBe('normal')
  })
  it('setzt data-density am <html>', () => {
    const attrs: Record<string, string> = {}
    const doc = { documentElement: { setAttribute: (k: string, v: string) => (attrs[k] = v) } } as unknown as Document
    applyDensity('compact', doc)
    expect(attrs['data-density']).toBe('compact')
  })
})
