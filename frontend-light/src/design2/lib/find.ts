// Finding text inside an open document (docs/DESIGN2.md §4.3b): texts outside the PDF viewer, which searches its pages itself.
// Pure functions, except `markIn` (CSS Custom Highlight API: marks text without touching the elements).

/** Without accents and in lower case, every character stays at its place (the viewer ignores accents, too) */
export function fold(s: string): string {
  const plain = s.replace(/[À-ɏ]/g, (c) => c.normalize('NFD')[0]).toLowerCase()
  return plain.length === s.length ? plain : s
}

/** Places of the searched texts, in order, without overlaps */
export function findAll(text: string, terms: string[]): { start: number; end: number }[] {
  const parts = terms.map((x) => fold(x.trim()).replace(/[.*+?^${}()|[\]\\]/g, '\\$&').replace(/\s+/g, '\\s+')).filter(Boolean)
  if (!parts.length) return []
  const re = new RegExp(parts.sort((a, b) => b.length - a.length).join('|'), 'g')
  return [...fold(text).matchAll(re)].map((m) => ({ start: m.index, end: m.index + m[0].length }))
}

/** The first place with some text around it */
export function snippet(text: string, terms: string[], around = 40): string {
  const hit = findAll(text, terms)[0]
  if (!hit) return ''
  const from = Math.max(0, hit.start - around)
  const to = Math.min(text.length, hit.end + around)
  return `${from ? '…' : ''}${text.slice(from, to).replace(/\s+/g, ' ').trim()}${to < text.length ? '…' : ''}`
}

/** Words the server marked in a search result (`<b>word</b>`) */
export function markedWords(html: string | null | undefined): string[] {
  return [...new Set([...(html ?? '').matchAll(/<b>([^<]+)<\/b>/g)].map((m) => m[1].toLowerCase()).filter((w) => w.length > 1))]
}

const ALL = 'd2-find'
const NOW = 'd2-find-now'

/** Marks the terms in every `[data-find]` below `root`; returns the places. Browsers without the API only get no marks. */
export function markIn(root: ParentNode | null | undefined, terms: string[]): Range[] {
  const ranges: Range[] = []
  for (const el of terms.length && root ? root.querySelectorAll('[data-find]') : []) {
    const walk = document.createTreeWalker(el, NodeFilter.SHOW_TEXT)
    while (walk.nextNode()) {
      for (const { start, end } of findAll(walk.currentNode.nodeValue ?? '', terms)) {
        const r = new Range()
        r.setStart(walk.currentNode, start)
        r.setEnd(walk.currentNode, end)
        ranges.push(r)
      }
    }
  }
  if (typeof Highlight !== 'undefined') {
    if (ranges.length) CSS.highlights.set(ALL, new Highlight(...ranges))
    else CSS.highlights.delete(ALL)
    CSS.highlights.delete(NOW)
  }
  return ranges
}

/** Scrolls one of the places into view and marks it more strongly */
export function showRange(r: Range) {
  if (typeof Highlight !== 'undefined') {
    const now = new Highlight(r)
    now.priority = 1
    CSS.highlights.set(NOW, now)
  }
  const box = r.startContainer.parentElement?.closest('.d2-scroll')
  if (box) box.scrollTop += r.getBoundingClientRect().top - box.getBoundingClientRect().top - box.clientHeight / 3
}
