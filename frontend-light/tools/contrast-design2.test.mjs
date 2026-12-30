// Contrast of the design tokens of the PaperRust design (WCAG 2.x, text ≥ 4.5:1, large/bold controls ≥ 3:1) – light and dark,
// read directly from styles/tokens.css and, for every color set, styles/colors.css (docs/DESIGN2.md §2).
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { describe, expect, it } from 'vitest'

const read = (p) => fs.readFileSync(path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../src/design2', p), 'utf8').replaceAll('\r\n', '\n')
const css = read('styles/tokens.css')
const colorsCss = read('styles/colors.css')
function block(sel, css) {
  const i = css.indexOf(sel)
  if (i < 0) throw new Error(`missing: ${sel}`)
  const body = css.slice(css.indexOf('{', i) + 1, css.indexOf('}', i))
  return Object.fromEntries([...body.matchAll(/--(d2-[\w-]+):\s*(#[0-9a-f]{6})/gi)].map((m) => [m[1], m[2]]))
}
const light = block(':root {', css)
const dark = { ...light, ...block(":root[data-theme='dark'] {", css) }

/** The color sets of the settings: tokens of one set alone, light, dark and "like the system" */
const ids = [...read('lib/theme.ts').match(/COLOR_SETS = \[(.*?)\]/)[1].matchAll(/'(\w+)'/g)].map((m) => m[1])
const sets = ids.map((id) => {
  const at = `[data-colors='${id}']`
  return { id, light: block(`${at} {`, colorsCss), dark: block(`\n[data-theme='dark'] ${at} {`, colorsCss), auto: block(`  [data-theme='auto'] ${at} {`, colorsCss) }
})

const lum = (hex) => {
  const c = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255).map((v) => (v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4))
  return 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}
export const ratio = (a, b) => {
  const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p)
  return (x + 0.05) / (y + 0.05)
}

/** [foreground, background, minimum value] */
const PAIRS = [
  ['d2-text', 'd2-bg', 4.5],
  ['d2-frame-text', 'd2-frame', 4.5],
  ['d2-frame-text', 'd2-frame-hover', 4.5],
  ['d2-frame-text-2', 'd2-frame', 4.5],
  ['d2-frame-text-2', 'd2-frame-hover', 4.5],
  ['d2-frame-text-3', 'd2-frame-field', 4.5],
  ['d2-frame-field', 'd2-frame-text-2', 4.5], // number on the bell
  ['d2-frame-on-text', 'd2-frame-on', 4.5],
  ['d2-on-accent', 'd2-frame-accent', 4.5],
  ['d2-on-accent', 'd2-frame-accent-hover', 4.5],
  ['d2-frame-accent', 'd2-frame', 3], // Upload button, focus ring
  ['d2-frame-brand', 'd2-frame', 3],
  ['d2-frame-info', 'd2-frame', 3], // pips below the bell
  ['d2-frame-ok', 'd2-frame', 3],
  ['d2-frame-danger', 'd2-frame', 3],
  ['d2-frame-text-3', 'd2-frame', 4.5],
  ['d2-frame-text-3', 'd2-frame-hover', 4.5],
  ['d2-text', 'd2-surface', 4.5],
  ['d2-text', 'd2-surface-3', 4.5],
  ['d2-text-2', 'd2-surface', 4.5],
  ['d2-text-2', 'd2-bg', 4.5],
  ['d2-text-2', 'd2-surface-2', 4.5],
  ['d2-text-3', 'd2-surface', 4.5],
  ['d2-text-3', 'd2-bg', 4.5],
  ['d2-text-3', 'd2-surface-2', 4.5],
  ['d2-accent-text', 'd2-surface', 4.5],
  ['d2-accent-text', 'd2-accent-soft', 4.5],
  ['d2-accent-text', 'd2-bg', 4.5],
  ['d2-on-accent', 'd2-accent', 4.5],
  ['d2-on-accent', 'd2-accent-hover', 4.5],
  ['d2-danger', 'd2-surface', 4.5],
  ['d2-ok', 'd2-surface', 4.5],
  ['d2-warn', 'd2-warn-soft', 4.5],
  ['d2-warn', 'd2-surface', 4.5],
  ['d2-info', 'd2-surface', 4.5],
  ['d2-accent', 'd2-surface', 3], // Focus rings, brands, active lines
  ['d2-border-strong', 'd2-surface', 1.9], // Input field border (plus label/focus)
]

describe('Kontrast Design-Tokens', () => {
  for (const [name, t] of sets.flatMap((s) => [
    [`${s.id} hell`, { ...light, ...s.light }],
    [`${s.id} dunkel`, { ...dark, ...s.dark }],
  ]))
    it(name, () => {
      const bad = PAIRS.filter(([f, b, min]) => ratio(t[f], t[b]) < min).map(([f, b, min]) => `${f} auf ${b}: ${ratio(t[f], t[b]).toFixed(2)} < ${min}`)
      expect(bad).toEqual([])
    })
  it('every color set defines the same tokens, light, dark and like the system', () => {
    const want = Object.keys(sets[0].light)
    expect(want.length).toBeGreaterThan(20)
    for (const s of sets) {
      expect(Object.keys(s.light), s.id).toEqual(want)
      expect(Object.keys(s.dark), s.id).toEqual(want)
      expect(s.auto, s.id).toEqual(s.dark)
      // a token in both files would depend on the order of the files
      expect(want.filter((k) => k in light), s.id).toEqual([])
    }
  })
  it('Akzent ist Rost #B7410E', () => {
    expect(light['d2-accent'].toLowerCase()).toBe('#b7410e')
    expect(dark['d2-accent'].toLowerCase()).toBe('#b7410e')
  })
})
