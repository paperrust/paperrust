// Where a search matched: words of the simple search (title & content) inside a title. Pure functions.
import type { FilterRule } from '../../lib/filter-rules'
import { getText } from './filters'

/** Words of the simple search, without signs around them */
export function searchWords(rules: FilterRule[]): string[] {
  return [...new Set(getText(rules).toLowerCase().split(/\s+/).map((w) => w.replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, '')).filter((w) => w.length > 1))]
}

/** Text in pieces, `hit` = one of the words (also inside a longer word, as the search finds it) */
export function markWords(text: string, words: string[]): { s: string; hit: boolean }[] {
  if (!words.length) return [{ s: text, hit: false }]
  const re = new RegExp(`(${[...words].sort((a, b) => b.length - a.length).map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|')})`, 'giu')
  return text.split(re).map((s, i) => ({ s, hit: i % 2 === 1 })).filter((x) => x.s)
}
