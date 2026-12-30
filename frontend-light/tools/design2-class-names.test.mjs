// The classic components bring Bootstrap's global styles along as soon as one of their pages was opened. A component of
// the PaperRust design whose own class has the name of a Bootstrap component then changes its look (rows of the folder
// tree broke into three lines, `.toast:not(.show)` hides).
import { expect, it as test } from 'vitest'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'src', 'design2')
const BOOTSTRAP = ['row', 'col', 'container', 'card', 'toast', 'progress', 'nav', 'badge', 'alert', 'modal', 'dropdown', 'btn', 'table', 'collapse', 'fade', 'tooltip', 'popover', 'accordion', 'spinner-border']

test('own classes of the PaperRust design do not have the name of a Bootstrap component', () => {
  const bad = []
  for (const f of fs.readdirSync(root, { recursive: true }).map(String)) {
    if (!f.endsWith('.svelte')) continue
    const style = fs.readFileSync(path.join(root, f), 'utf8').match(/<style[^>]*>([\s\S]*)<\/style>/)?.[1] ?? ''
    // :global(…) addresses the classic components themselves
    const own = style.replace(/\/\*[\s\S]*?\*\//g, '').replace(/:global\((?:[^()]|\([^()]*\))*\)/g, '')
    for (const c of BOOTSTRAP) if (new RegExp(`\\.${c}(?![\\w-])`).test(own)) bad.push(`${f.replace(/\\/g, '/')}: .${c}`)
  }
  expect(bad).toEqual([])
})
