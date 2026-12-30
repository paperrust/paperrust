// Vitest: home page components (docs/DESIGN2-ENTWIRREN.md §4) and lanes of the year bar.
import { describe, expect, it } from 'vitest'
import { donutSegments, fileTypeRows } from './filetypes'
import { chartOf, defaultWidgets, dropTarget, homeViews, moveWidget, moveWidgetBeside, moveWidgetTo, normalizeWidgets, serializeWidgets, setChart, toggleWidget, visibleWidgets, WIDGET_IDS } from './widgets'
import { groupItems, NO_GROUP } from '../lib/timeline'
import type { TimelineItem } from '../api/assist'

describe('Startseite: Bausteine', () => {
  it('Vorgabe für neue Benutzer: Posteingang, Fristen, Zuletzt hinzugefügt, Ansichten (+ Frage mit KI)', () => {
    expect(visibleWidgets(defaultWidgets(false), false)).toEqual(['inbox', 'deadlines', 'recent', 'views', 'filetypes'])
    expect(visibleWidgets(defaultWidgets(true), true)).toEqual(['ask', 'inbox', 'deadlines', 'recent', 'views', 'filetypes', 'ai'])
    expect(defaultWidgets(true).map((w) => w.id)).toEqual(WIDGET_IDS)
    // nothing stored / unreadable → default
    expect(normalizeWidgets(undefined, false)).toEqual(defaultWidgets(false))
    expect(normalizeWidgets(null, true)).toEqual(defaultWidgets(true))
    expect(normalizeWidgets('x', false)).toEqual(defaultWidgets(false))
  })
  it('gespeicherte Auswahl: Reihenfolge bleibt, Unbekanntes/Doppeltes fällt weg, Neues ausgeschaltet angehängt', () => {
    const l = normalizeWidgets([{ id: 'year', on: true }, { id: 'nope', on: true }, { id: 'inbox', on: false }, { id: 'year', on: false }, 'stats'], false)
    expect(l.slice(0, 3)).toEqual([
      { id: 'year', on: true },
      { id: 'inbox', on: false },
      { id: 'stats', on: true },
    ])
    expect(l).toHaveLength(WIDGET_IDS.length)
    expect(l.slice(3).every((w) => !w.on)).toBe(true)
    expect(visibleWidgets(l, false)).toEqual(['year', 'stats'])
  })
  it('„Frage ans Archiv“ nur sichtbar, wenn KI eingeschaltet ist', () => {
    const l = normalizeWidgets([{ id: 'ask', on: true }, { id: 'inbox', on: true }], false)
    expect(visibleWidgets(l, false)).toEqual(['inbox'])
    expect(visibleWidgets(l, true)).toEqual(['ask', 'inbox'])
  })
  it('verschieben (geklemmt), ein-/ausschalten, Speicherform', () => {
    const l = defaultWidgets(false)
    expect(moveWidget(l, 1, -1).map((w) => w.id).slice(0, 2)).toEqual(['inbox', 'ask'])
    expect(moveWidget(l, 0, -1)).toEqual(l)
    expect(moveWidget(l, l.length - 1, 1)).toEqual(l)
    expect(moveWidgetTo(l, 0, 99).at(-1)?.id).toBe('ask')
    expect(moveWidgetTo(l, 5, 1).map((w) => w.id).slice(0, 3)).toEqual(['ask', 'year', 'inbox'])
    const t = toggleWidget(l, 'stats', true)
    expect(t.find((w) => w.id === 'stats')?.on).toBe(true)
    expect(l.find((w) => w.id === 'stats')?.on).toBe(false) // unchanged
    expect(serializeWidgets([{ id: 'inbox', on: true, extra: 1 } as any])).toEqual([{ id: 'inbox', on: true }])
    expect(normalizeWidgets(JSON.parse(JSON.stringify(serializeWidgets(t))), false)).toEqual(t)
  })
  it('auf der Startseite ablegen: vor/nach dem Ziel, ausgeblendete behalten ihren Platz', () => {
    const l = defaultWidgets(false)
    expect(moveWidgetBeside(l, 'views', 'inbox', false).map((w) => w.id).slice(0, 3)).toEqual(['ask', 'views', 'inbox'])
    expect(moveWidgetBeside(l, 'inbox', 'recent', true).map((w) => w.id).slice(0, 4)).toEqual(['ask', 'deadlines', 'recent', 'inbox'])
    expect(moveWidgetBeside(l, 'inbox', 'inbox', true)).toEqual(l)
    expect(moveWidgetBeside(l, 'inbox', 'views', true)).toHaveLength(l.length)
  })
  it('Ablegen auch im leeren Raum: am Ende, neben einem einzelnen Baustein, zwischen den Zeilen', () => {
    const box = (id: any, left: number, top: number, w = 100) => ({ id, left, right: left + w, top, bottom: top + 100 })
    // row 1: inbox, recent, views · row 2: stats alone · row 3: year (full width) · row 4: upload
    const b = [box('inbox', 0, 0), box('recent', 110, 0), box('views', 220, 0), box('stats', 0, 110), box('year', 0, 220, 320), box('upload', 0, 330)]
    const at = (x: number, y: number) => dropTarget(b, x, y, 320)
    expect(at(120, 50)).toEqual({ id: 'recent', after: false })
    expect(at(280, 160)).toEqual({ id: 'stats', after: true })
    expect(at(300, 380)).toEqual({ id: 'upload', after: true })
    expect(at(10, 900)).toEqual({ id: 'upload', after: true })
    expect(at(300, 230)).toEqual({ id: 'year', after: false })
    expect(at(10, 310)).toEqual({ id: 'year', after: true })
    expect(at(105, 50)?.id).toMatch(/inbox|recent/)
    expect(dropTarget([], 1, 1, 320)).toBeNull()
  })
  it('Diagrammtyp: Vorgabe Balken, Ring wird gespeichert, Unbekanntes und andere Bausteine ohne Wirkung', () => {
    const l = defaultWidgets(false)
    expect(chartOf(l, 'filetypes')).toBe('bar')
    const d = setChart(l, 'filetypes', 'donut')
    expect(normalizeWidgets(serializeWidgets(d), false)).toEqual(d)
    expect(chartOf(toggleWidget(moveWidget(d, 7, -3), 'filetypes', false), 'filetypes')).toBe('donut')
    expect(serializeWidgets(setChart(d, 'filetypes', 'bar'))).toEqual(serializeWidgets(l))
    expect(normalizeWidgets([{ id: 'filetypes', on: true, chart: 'x' }, { id: 'stats', on: true, chart: 'donut' }], false).slice(0, 2)).toEqual([{ id: 'filetypes', on: true }, { id: 'stats', on: true }])
  })
  it('gespeicherte Ansichten auf der Startseite: sichtbar + Sortierung, Rest angehängt', () => {
    const views = [{ id: 1 }, { id: 2 }, { id: 3 }, { id: 4 }]
    expect(homeViews(views, [1, 3, 4], [4, 9])).toEqual([{ id: 4 }, { id: 1 }, { id: 3 }])
    expect(homeViews(views, undefined, undefined)).toEqual([])
    expect(homeViews(views, ['2'], null)).toEqual([{ id: 2 }])
  })
})

describe('Jahresleiste: Bahnen nach Dokumenttyp oder Tag', () => {
  const it_ = (id: string, doc: number, type: string | null): TimelineItem => ({ id, kind: 'due', date: '2026-05-01', title: id, document: { id: doc, title: id, documentType: type } })
  const items = [it_('a', 1, 'Rechnung'), it_('b', 2, 'Vertrag'), it_('c', 3, null), it_('d', 4, 'rechnung')]
  it('nach Dokumenttyp (Name, ohne Groß/Klein), „ohne“ zuletzt', () => {
    const l = groupItems(items, 'type', 'Ohne Dokumenttyp')
    expect(l.map((x) => [x.name, x.items.map((i) => i.id)])).toEqual([
      ['Rechnung', ['a', 'd']],
      ['Vertrag', ['b']],
      ['Ohne Dokumenttyp', ['c']],
    ])
    expect(l.at(-1)?.key).toBe(NO_GROUP)
  })
  it('nach Tag: Dokument in jeder seiner Tag-Bahnen, unbekannte Tags ignoriert, Farbe vom Tag', () => {
    const tags: Record<number, number[]> = { 1: [10, 11], 2: [11], 3: [99], 4: [] }
    const info: Record<number, { name: string; color: string }> = { 10: { name: 'Steuer', color: '#a00' }, 11: { name: 'Auto', color: '#0a0' } }
    const l = groupItems(items, 'tag', 'Ohne Tag', (d) => tags[d] ?? [], (id) => info[id])
    expect(l.map((x) => [x.name, x.color, x.items.map((i) => i.id)])).toEqual([
      ['Auto', '#0a0', ['a', 'b']],
      ['Steuer', '#a00', ['a']],
      ['Ohne Tag', null, ['c', 'd']],
    ])
  })
  it('ohne Einträge ohne Gruppe keine „ohne“-Bahn', () => {
    expect(groupItems([it_('a', 1, 'X')], 'type', 'Ohne').map((x) => x.key)).toEqual(['t:x'])
    expect(groupItems([], 'tag', 'Ohne')).toEqual([])
  })
})

describe('Dokumente nach Dateityp', () => {
  const c = (mime_type: string, mime_type_count: number) => ({ mime_type, mime_type_count })
  it('größte zuerst, Kurzname, Anteil; unbekannter Typ behält den MIME-Namen', () => {
    expect(fileTypeRows([c('image/png', 1), c('application/pdf', 8), c('x/y', 1)], 'Other').map((r) => [r.label, r.count, r.share])).toEqual([
      ['PDF', 8, 0.8],
      ['PNG', 1, 0.1],
      ['x/y', 1, 0.1],
    ])
    expect(fileTypeRows(undefined, 'Other')).toEqual([])
  })
  it('Ring: Lücken zwischen den Teilen, ein einziger Typ ist ein voller Ring, kleine Teile bleiben sichtbar', () => {
    expect(donutSegments([1])).toEqual([{ start: 0, len: 100 }])
    const d = donutSegments([0.75, 0.249, 0.001])
    expect(d[1].start).toBeCloseTo(75)
    expect(d[0].len).toBeLessThan(75)
    expect(d[2].len).toBeGreaterThan(0.5)
  })
  it('viele Typen: Rest zusammengefasst, Summe bleibt', () => {
    const all = [9, 8, 7, 6, 5, 4, 3].map((n, i) => c(`x/${i}`, n))
    const rows = fileTypeRows(all, 'Other')
    expect(rows).toHaveLength(6)
    expect(rows[5]).toMatchObject({ mime: null, label: 'Other', count: 7, name: 'x/5, x/6' })
    expect(rows.reduce((n, r) => n + r.share, 0)).toBeCloseTo(1)
    // Legend of the donut: every type
    expect(fileTypeRows(all, 'Other', Infinity).map((r) => r.count)).toEqual([9, 8, 7, 6, 5, 4, 3])
    expect(fileTypeRows(all.slice(0, 6), 'Other').every((r) => r.mime)).toBe(true)
  })
})
