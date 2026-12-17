// PR-087: depth, work and output of the Markdown renderer are bounded; beyond a limit a readable plain-text
// fallback is returned instead of freezing the tab or throwing a stack error.
import { describe, expect, it } from 'vitest'
import { MD_LIMITS, renderInline, renderMarkdown } from './markdown'

const isFallback = (html: string) => html.startsWith('<pre class="md-fallback">') && html.endsWith('</pre>')

describe('markdown budget', () => {
  it('normal notes are unchanged', () => {
    expect(renderMarkdown('> quote\n> **b**')).toBe('<blockquote><p>quote<br><strong>b</strong></p></blockquote>')
    expect(renderMarkdown('> > nested')).toBe('<blockquote><blockquote><p>nested</p></blockquote></blockquote>')
  })
  it('deeply nested blockquotes fall back instead of exhausting the stack', () => {
    const html = renderMarkdown('>'.repeat(50_000) + ' x')
    expect(isFallback(html)).toBe(true)
    expect(html).toContain('&gt;&gt;&gt;')
  })
  it('nesting just inside the limit still renders', () => {
    expect(renderMarkdown('> '.repeat(MD_LIMITS.depth) + 'x')).toContain('<blockquote>')
  })
  it('a wide table with many short rows falls back (cells = columns x rows)', () => {
    const head = '|' + 'a|'.repeat(500)
    const sep = '|' + '-|'.repeat(500)
    const html = renderMarkdown([head, sep, ...Array.from({ length: 1000 }, () => '|x|')].join('\n'))
    expect(isFallback(html)).toBe(true)
    expect(html.length).toBeLessThan(20_000)
  })
  it('oversized input is cut in the fallback and stays escaped', () => {
    const html = renderMarkdown('<b>' + 'x'.repeat(MD_LIMITS.input + 10))
    expect(isFallback(html)).toBe(true)
    expect(html).toContain('&lt;b&gt;')
    expect(html.length).toBeLessThan(MD_LIMITS.input + 200)
  })
  it('a very long inline run is not scanned for markers (stays plain, escaped)', () => {
    const t0 = Date.now()
    const html = renderMarkdown('**a '.repeat(40_000))
    expect(Date.now() - t0).toBeLessThan(2000)
    expect(html).not.toContain('<strong>')
    expect(renderInline('<i>' + '*'.repeat(MD_LIMITS.inline + 1))).toContain('&lt;i&gt;')
  })
  it('inline nesting is bounded', () => {
    let s = 'x'
    for (let i = 0; i < 40; i++) s = i % 2 ? `**${s}**` : `~~${s}~~`
    const html = renderInline(s)
    expect(html).toContain('x')
    // the innermost levels are no longer interpreted: their markers stay as text
    expect(/\*\*|~~/.test(html)).toBe(true)
  })
})
