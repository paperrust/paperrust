import { describe, expect, it } from 'vitest'
import { areasOnPages, collectAreas, confirmedTerms, cssBox, errorText, formatBytes, newestVersionId, normRect, pinVersion, redactBody, redactFailure, toPdf, toViewport, usableRect } from './pdf-tools-api'

describe('pdf-tools helpers', () => {
  it('normalizes and filters rectangles', () => {
    expect(normRect([10, 20, 0, 5])).toEqual([0, 5, 10, 20])
    expect(usableRect([0, 0, 1, 10])).toBe(false)
    expect(usableRect([0, 0, 5, 5])).toBe(true)
    expect(usableRect([0, 0, NaN, 5])).toBe(false)
  })

  it('collects drawn areas and only confirmed hits', () => {
    const drawn = [{ page: 1, rect: [5, 5, 1, 1] as [number, number, number, number] }]
    const hits = [
      { page: 2, term: 'a', context: 'a', rects: [[1, 1, 2, 2] as [number, number, number, number]] },
      { page: 3, term: 'a', context: 'a', rects: [[3, 3, 4, 4] as [number, number, number, number]] },
    ]
    expect(collectAreas(drawn, hits, new Set([1]))).toEqual([
      { page: 1, rect: [1, 1, 5, 5] },
      { page: 3, rect: [3, 3, 4, 4] },
    ])
  })

  it('converts between PDF points and viewport pixels like pdf.js', () => {
    // pdf.js PageViewport for 612×792, scale 1.25, without rotation: [s, 0, 0, -s, 0, h*s]
    const s = 1.25
    const m = [s, 0, 0, -s, 0, 792 * s] as [number, number, number, number, number, number]
    expect(toViewport(m, 72, 700)).toEqual([90, 115])
    const [x, y] = toPdf(m, 90, 115)
    expect(x).toBeCloseTo(72)
    expect(y).toBeCloseTo(700)
    expect(cssBox(m, [72, 690, 172, 720])).toEqual({ left: 90, top: 90, width: 125, height: 37.5 })
    // rotated 90°: [0, s, s, 0, 0, 0]
    const r: [number, number, number, number, number, number] = [0, s, s, 0, 0, 0]
    const [rx, ry] = toPdf(r, ...toViewport(r, 10, 20))
    expect(rx).toBeCloseTo(10)
    expect(ry).toBeCloseTo(20)
  })

  it('formats sizes and errors', () => {
    expect(formatBytes(512)).toBe('512 B')
    expect(formatBytes(2048)).toBe('2.0 KB')
    expect(formatBytes(5 * 1024 * 1024)).toBe('5.0 MB')
    expect(errorText({ body: { detail: 'nope' } })).toBe('nope')
    expect(errorText({ body: { terms: ['bad'] } })).toBe('bad')
    expect(errorText(new Error('x'))).toBeUndefined()
  })

  // Audit PR-388/PR-389: the request names the version the marks were made on and the confirmed terms
  it('binds the request to the shown version and the confirmed terms', () => {
    const areas = [{ page: 1, rect: [1, 1, 5, 5] as [number, number, number, number] }]
    expect(redactBody(areas, false)).toEqual({ areas, remove_metadata: false })
    expect(redactBody(areas, true, { sourceVersion: 12, verifyTerms: ['IBAN'], versionLabel: 'x' })).toEqual({
      areas,
      remove_metadata: true,
      source_version: 12,
      verify_terms: ['IBAN'],
      version_label: 'x',
    })
    expect(redactBody(areas, false, { sourceVersion: 12, verifyTerms: [] })).toEqual({ areas, remove_metadata: false, source_version: 12 })
  })

  it('takes the terms of confirmed hits only, each once', () => {
    const r = [[1, 1, 2, 2] as [number, number, number, number]]
    const hits = [
      { page: 1, term: 'Anna', context: '', rects: r },
      { page: 2, term: 'Anna', context: '', rects: r },
      { page: 2, term: 'IBAN', context: '', rects: r },
      { page: 3, term: 'Bob', context: '', rects: r },
    ]
    expect(confirmedTerms(hits, new Set([0, 1, 3]))).toEqual(['Anna', 'Bob'])
    expect(confirmedTerms(hits, new Set())).toEqual([])
  })

  it('knows the newest version and pins the preview to it', () => {
    expect(newestVersionId([{ id: 12 }, { id: 11 }, { id: 10 }], 10)).toBe(12)
    expect(newestVersionId(undefined, 10)).toBe(10)
    expect(newestVersionId([], 10)).toBe(10)
    const src = 'http://127.0.0.1:8330/api/documents/10/preview/?original=true'
    expect(pinVersion(src, 12, 10)).toBe(`${src}&version=12`)
    expect(pinVersion(src, 10, 10)).toBe(src)
    expect(pinVersion(src, undefined, 10)).toBe(src)
  })

  it('tells a stale confirmation (409) and a failed verification (422) from other errors', () => {
    expect(redactFailure({ status: 409, body: { detail: 'newer' } })).toBe('stale')
    expect(redactFailure({ status: 422, body: { detail: 'left' } })).toBe('unverified')
    expect(redactFailure({ status: 422, body: { detail: 'tool' } }, false)).toBe('other')
    expect(redactFailure({ status: 400, body: { areas: ['bad'] } })).toBe('other')
    expect(redactFailure(new Error('x'))).toBe('other')
    // 503: only the "mark not recorded" answer asks for a retry; a missing tool keeps the server text
    const notRecorded = 'The redaction could not be recorded, so no version was created. Nothing was changed; please try again.'
    expect(redactFailure({ status: 503, body: { detail: notRecorded } })).toBe('not_recorded')
    expect(redactFailure({ status: 503, body: { detail: notRecorded } }, false)).toBe('not_recorded')
    expect(redactFailure({ status: 503, body: { detail: 'paperrust-pdftool is not installed' } })).toBe('other')
    expect(redactFailure({ status: 500, body: { detail: notRecorded } })).toBe('other')
  })

  it('drops drawn areas of pages that no longer exist after a reload', () => {
    const r = [1, 1, 5, 5] as [number, number, number, number]
    expect(areasOnPages([{ page: 1, rect: r }, { page: 4, rect: r }], 3)).toEqual([{ page: 1, rect: r }])
  })
})
