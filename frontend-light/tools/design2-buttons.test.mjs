// Guard for the button standard of the PaperRust design (docs/DESIGN2.md §2): borderless only without text, icon-only
// buttons with a tooltip, deleting red with the trash icon, no icon on Save/Cancel/Close/Done/Apply.
import { expect, it as test } from 'vitest'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'src', 'design2')
const files = fs.readdirSync(root, { recursive: true }).map(String).filter((f) => f.endsWith('.svelte'))

/** All <button>/<a>/<label> with the class d2-btn: { at, tag, body } */
function buttons(file) {
  const s = fs.readFileSync(path.join(root, file), 'utf8')
  const out = []
  for (const m of s.matchAll(/<(button|a|label)\b/g)) {
    // end of the opening tag: the first > outside of quotes and braces
    let i = m.index + m[0].length
    for (let depth = 0, quote = ''; i < s.length; i++) {
      const c = s[i]
      if (quote) quote = c === quote ? '' : quote
      else if (!depth && (c === '"' || c === "'")) quote = c
      else if (c === '{') depth++
      else if (c === '}') depth--
      else if (c === '>' && !depth) break
    }
    const tag = s.slice(m.index, i)
    if (/class="[^"]*\bd2-btn\b/.test(tag)) out.push({ at: `${file.replace(/\\/g, '/')}:${s.slice(0, m.index).split('\n').length}`, tag, body: s.slice(i + 1, s.indexOf(`</${m[1]}>`, i)) })
  }
  return out
}
const all = files.flatMap(buttons)
const cls = (b) => b.tag.match(/class="([^"]*)"/)[1].split(/\s+/)
const has = (b, c) => cls(b).includes(c)
const bad = (f) => all.filter(f).map((b) => b.at)

test('findet die Knöpfe', () => expect(all.length).toBeGreaterThan(150))
test('ohne Rahmen nur Knöpfe ohne Text (und das Benutzermenü)', () => {
  expect(bad((b) => has(b, 'ghost') && !has(b, 'icon') && !has(b, 'user'))).toEqual([])
})
test('Knöpfe nur mit Symbol haben Name und Tooltip', () => {
  expect(bad((b) => has(b, 'icon') && !(/ aria-label=/.test(b.tag) && / title=/.test(b.tag)))).toEqual([])
})
test('Löschen ist rot mit Papierkorb', () => {
  expect(bad((b) => /<Icon name="trash"|t\('common\.delete'\)/.test(b.body) && !(/\bdanger\b/.test(b.tag) && b.body.includes('<Icon name="trash"')))).toEqual([])
})
test('Speichern, Abbrechen, Schließen, Fertig, Anwenden ohne Symbol', () => {
  expect(bad((b) => /t\('(common\.(save|cancel|close|done)|m\.auto\.done|m\.visibility\.apply)'/.test(b.body) && b.body.includes('<Icon'))).toEqual([])
})
