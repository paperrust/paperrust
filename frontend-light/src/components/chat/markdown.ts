// Small, safe Markdown renderer for chat answers (stand-in for pipes/markdown.pipe.ts, which uses `marked` with
// gfm + breaks). Chat content is untrusted: every text piece is HTML-escaped, raw HTML and images stay text,
// links only with http/https/mailto (target=_blank, rel=noopener noreferrer nofollow, hostname appended like
// upstream). Supported: paragraphs with line breaks, headings, ordered/unordered lists, fenced code blocks (no
// indented ones), blockquotes, GFM tables, inline code, bold, italic, strikethrough, links.

// Rendering runs synchronously in the UI thread on text written by other users (shared notes) or a model, so
// depth, work and output are bounded. Beyond a limit the text is shown as escaped plain text instead (fallback).

const ALLOWED_LINK_PROTOCOLS = new Set(['http:', 'https:', 'mailto:'])

/** Limits of one renderMarkdown call */
export const MD_LIMITS = {
  /** characters of input rendered as Markdown */
  input: 200_000,
  /** nesting of blockquotes and of inline markers */
  depth: 12,
  /** characters of one inline run (line, cell) that are still scanned for markers */
  inline: 10_000,
  /** table cells (columns x rows, missing cells included) */
  cells: 10_000,
  /** characters of generated HTML */
  output: 1_000_000,
}

class OverBudget extends Error {}
interface Budget {
  cells: number
  out: number
}
const newBudget = (): Budget => ({ cells: 0, out: 0 })
function spend(b: Budget, html: string): string {
  b.out += html.length
  if (b.out > MD_LIMITS.output) throw new OverBudget()
  return html
}

export function escapeHtml(s: string): string {
  return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&#39;')
}

function allowedUrl(href: string): URL | null {
  try {
    const url = new URL(href)
    return ALLOWED_LINK_PROTOCOLS.has(url.protocol) ? url : null
  } catch {
    return null
  }
}

const INLINE = /`([^`\n]+)`|!?\[([^\]\n]*)\]\(([^)\s]+)(?:\s+"[^"\n]*")?\)|\*\*(?=\S)([\s\S]*?\S)\*\*|__(?=\S)([\s\S]*?\S)__|~~(?=\S)([\s\S]*?\S)~~|\*(?=[^\s*])([^*\n]*?[^\s*])\*/g

/** Inline Markdown → HTML (escaped) */
export function renderInline(raw: string): string {
  try {
    return inline(raw, newBudget(), 0)
  } catch {
    return escapeHtml(raw)
  }
}

function inline(raw: string, b: Budget, depth: number): string {
  // too long or too deeply nested: plain text, no marker scan (the scan is quadratic in the worst case)
  if (raw.length > MD_LIMITS.inline || depth > MD_LIMITS.depth) return spend(b, escapeHtml(raw))
  let out = ''
  let last = 0
  const re = new RegExp(INLINE.source, 'g')
  let m: RegExpExecArray | null
  while ((m = re.exec(raw))) {
    out += escapeHtml(raw.slice(last, m.index))
    last = m.index + m[0].length
    if (m[1] !== undefined) out += `<code>${escapeHtml(m[1])}</code>`
    else if (m[3] !== undefined) {
      if (m[0].startsWith('!')) {
        out += escapeHtml(m[0]) // images: plain text
        continue
      }
      const url = allowedUrl(m[3])
      const text = inline(m[2] ?? '', b, depth + 1)
      if (!url) out += text
      else {
        out += `<a target="_blank" rel="noopener noreferrer nofollow" href="${escapeHtml(m[3])}">${text}</a>`
        if (url.hostname) out += ` <span class="text-muted small">(${escapeHtml(url.hostname)})</span>`
      }
    } else if (m[4] !== undefined || m[5] !== undefined) out += `<strong>${inline(m[4] ?? m[5], b, depth + 1)}</strong>`
    else if (m[6] !== undefined) out += `<del>${inline(m[6], b, depth + 1)}</del>`
    else if (m[7] !== undefined) out += `<em>${inline(m[7], b, depth + 1)}</em>`
  }
  out += escapeHtml(raw.slice(last))
  // nested calls were already counted: only this level's own share is new, counting it in full stays conservative
  return spend(b, out)
}

const UL = /^\s{0,3}[-*+]\s+(.*)$/
const OL = /^\s{0,3}(\d+)[.)]\s+(.*)$/
const HEADING = /^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$/
const FENCE = /^\s{0,3}(```|~~~)/
const QUOTE = /^\s{0,3}>\s?(.*)$/
const TABLE_SEP = /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/
const HR = /^\s{0,3}([-*_])(\s*\1){2,}\s*$/

function splitRow(line: string): string[] {
  let s = line.trim()
  if (s.startsWith('|')) s = s.slice(1)
  if (s.endsWith('|')) s = s.slice(0, -1)
  return s.split('|').map((c) => c.trim())
}

/** Readable replacement when a limit is exceeded: the text itself, escaped, line breaks kept */
function fallback(value: string): string {
  const cut = value.length > MD_LIMITS.input
  return `<pre class="md-fallback">${escapeHtml(cut ? value.slice(0, MD_LIMITS.input) : value)}${cut ? '\n…' : ''}</pre>`
}

/** Block Markdown → HTML */
export function renderMarkdown(value: string | null | undefined): string {
  if (!value) return ''
  if (value.length > MD_LIMITS.input) return fallback(value)
  try {
    return blocks(value, newBudget(), 0)
  } catch {
    // over budget (or stack exhausted by an input the limits did not foresee): never break the surrounding view
    return fallback(value)
  }
}

function blocks(value: string, b: Budget, depth: number): string {
  const renderInline = (raw: string) => inline(raw, b, 0)
  const lines = value.replace(/\r\n?/g, '\n').split('\n')
  const out: string[] = []
  let i = 0
  const isBlockStart = (l: string) => UL.test(l) || OL.test(l) || HEADING.test(l) || FENCE.test(l) || QUOTE.test(l) || HR.test(l)
  while (i < lines.length) {
    const line = lines[i]
    if (!line.trim()) {
      i++
      continue
    }
    const fence = line.match(FENCE)
    if (fence) {
      const code: string[] = []
      i++
      while (i < lines.length && !lines[i].trimStart().startsWith(fence[1])) code.push(lines[i++])
      i++ // closing fence (or end)
      out.push(spend(b, `<pre><code>${escapeHtml(code.join('\n'))}${code.length ? '\n' : ''}</code></pre>`))
      continue
    }
    const h = line.match(HEADING)
    if (h) {
      out.push(`<h${h[1].length}>${renderInline(h[2])}</h${h[1].length}>`)
      i++
      continue
    }
    if (HR.test(line)) {
      out.push('<hr>')
      i++
      continue
    }
    if (line.includes('|') && i + 1 < lines.length && TABLE_SEP.test(lines[i + 1]) && lines[i + 1].includes('-')) {
      const head = splitRow(line)
      i += 2
      const rows: string[][] = []
      while (i < lines.length && lines[i].trim() && lines[i].includes('|')) rows.push(splitRow(lines[i++]))
      // every row is padded to the header width: bound the product, not just the input
      b.cells += head.length * (rows.length + 1)
      if (b.cells > MD_LIMITS.cells) throw new OverBudget()
      const th = head.map((c) => `<th>${renderInline(c)}</th>`).join('')
      const body = rows.map((r) => `<tr>${head.map((_, k) => `<td>${renderInline(r[k] ?? '')}</td>`).join('')}</tr>`).join('')
      out.push(`<table><thead><tr>${th}</tr></thead>${body ? `<tbody>${body}</tbody>` : ''}</table>`)
      continue
    }
    if (QUOTE.test(line)) {
      const inner: string[] = []
      while (i < lines.length && QUOTE.test(lines[i])) inner.push((lines[i++].match(QUOTE) as RegExpMatchArray)[1])
      if (depth >= MD_LIMITS.depth) throw new OverBudget()
      out.push(`<blockquote>${blocks(inner.join('\n'), b, depth + 1)}</blockquote>`)
      continue
    }
    const ordered = OL.test(line)
    if (ordered || UL.test(line)) {
      const re = ordered ? OL : UL
      const items: string[] = []
      const start = ordered ? parseInt((line.match(OL) as RegExpMatchArray)[1], 10) : 1
      while (i < lines.length) {
        const mm = lines[i].match(re)
        if (mm) {
          items.push(ordered ? mm[2] : mm[1])
          i++
        } else if (lines[i].trim() && /^\s{2,}/.test(lines[i]) && items.length) {
          items[items.length - 1] += '\n' + lines[i].trim()
          i++
        } else break
      }
      const lis = items.map((it) => `<li>${it.split('\n').map(renderInline).join('<br>')}</li>`).join('')
      out.push(ordered ? `<ol${start !== 1 ? ` start="${start}"` : ''}>${lis}</ol>` : `<ul>${lis}</ul>`)
      continue
    }
    const para: string[] = []
    while (i < lines.length && lines[i].trim() && !(para.length && isBlockStart(lines[i]))) para.push(lines[i++])
    out.push(`<p>${para.map((l) => renderInline(l.trim())).join('<br>')}</p>`)
  }
  return out.join('\n')
}
