// Further filters of the filter bar: excluded objects, "any of these tags", date added and relative dates, serial
// number, duplicates, advanced search and similar documents. Same rule types and the same notation of relative dates
// as the classic UI (lib/filter-editor/filter-editor-state.ts), so URLs and saved views work in both. Pure functions.
import type { FilterRule } from '../../lib/filter-rules'
import { msg } from '../../lib/i18n'
import {
  FILTER_ADDED_FROM,
  FILTER_ADDED_TO,
  FILTER_ASN,
  FILTER_ASN_GT,
  FILTER_ASN_ISNULL,
  FILTER_ASN_LT,
  FILTER_CREATED_FROM,
  FILTER_CREATED_TO,
  FILTER_DOES_NOT_HAVE_CORRESPONDENT,
  FILTER_DOES_NOT_HAVE_DOCUMENT_TYPE,
  FILTER_DOES_NOT_HAVE_STORAGE_PATH,
  FILTER_DOES_NOT_HAVE_TAG,
  FILTER_FULLTEXT_MORELIKE,
  FILTER_FULLTEXT_QUERY,
  FILTER_HAS_DUPLICATES,
  FILTER_HAS_TAGS_ALL,
  FILTER_HAS_TAGS_ANY,
  FILTER_SIMPLE_TEXT,
  FILTER_SIMPLE_TITLE,
  FILTER_TITLE_CONTENT,
} from '../../lib/filter-rule-type'
import type { ObjKind } from './filters'

const without = (rules: FilterRule[], ...types: number[]) => rules.filter((r) => !types.includes(r.rule_type))

// ---- Excluded objects, tags all/any -----------------------------------------------------------------

const EXCLUDE_RULES: Record<ObjKind, number> = {
  tags: FILTER_DOES_NOT_HAVE_TAG,
  correspondent: FILTER_DOES_NOT_HAVE_CORRESPONDENT,
  document_type: FILTER_DOES_NOT_HAVE_DOCUMENT_TYPE,
  storage_path: FILTER_DOES_NOT_HAVE_STORAGE_PATH,
}

export function getExcluded(rules: FilterRule[], kind: ObjKind): number[] {
  return rules.filter((r) => r.rule_type === EXCLUDE_RULES[kind] && r.value).map((r) => +r.value)
}

export function setExcluded(rules: FilterRule[], kind: ObjKind, ids: number[]): FilterRule[] {
  return [...without(rules, EXCLUDE_RULES[kind]), ...ids.map((id) => ({ rule_type: EXCLUDE_RULES[kind], value: String(id) }))]
}

export type TagMode = 'all' | 'any'

export function getTagMode(rules: FilterRule[]): TagMode {
  return rules.some((r) => r.rule_type === FILTER_HAS_TAGS_ANY) ? 'any' : 'all'
}

export const tagRule = (mode: TagMode) => (mode === 'any' ? FILTER_HAS_TAGS_ANY : FILTER_HAS_TAGS_ALL)

/** The chosen tags stay, only how they are combined changes */
export function setTagMode(rules: FilterRule[], mode: TagMode): FilterRule[] {
  return rules.map((r) => (r.rule_type === FILTER_HAS_TAGS_ALL || r.rule_type === FILTER_HAS_TAGS_ANY ? { ...r, rule_type: tagRule(mode) } : r))
}

// ---- Dates ------------------------------------------------------------------------------------------

export type DateKind = 'created' | 'added'
const DATE_RULES: Record<DateKind, { from: number; to: number }> = {
  created: { from: FILTER_CREATED_FROM, to: FILTER_CREATED_TO },
  added: { from: FILTER_ADDED_FROM, to: FILTER_ADDED_TO },
}

/** Relative dates in the order of the menu; `q` as in the search query (ranges in brackets, others in quotes) */
export const RELATIVE_DATES: { q: string; label: string }[] = [
  { q: '"today"', label: msg('common.today') },
  { q: '"yesterday"', label: msg('common.yesterday') },
  { q: '[-1 week to now]', label: msg('filter.within_1_week') },
  { q: '[-1 month to now]', label: msg('filter.within_1_month') },
  { q: '[-3 month to now]', label: msg('filter.within_3_months') },
  { q: '[-1 year to now]', label: msg('filter.within_1_year') },
  { q: '"previous week"', label: msg('filter.previous_week') },
  { q: '"this month"', label: msg('filter.month') },
  { q: '"previous month"', label: msg('common.previous_month') },
  { q: '"previous quarter"', label: msg('filter.previous_quarter') },
  { q: '"this year"', label: msg('filter.year') },
  { q: '"previous year"', label: msg('common.previous_year') },
]

// ---- Search in title, text and notes ----------------------------------------------------------------
// The simple search leaves out notes, so "search notes too" writes a search query of its own at the start of the rule:
// for each word (title:word* OR content:word* OR notes.note:word). The index knows no beginnings of words in notes.

const NOTES_PART = String.raw`\(title:("[^"]+"|[^\s"]+)\*? OR content:\1\*? OR notes\.note:\1\)`
const NOTES_QUERY = new RegExp(`^${NOTES_PART}(?: AND ${NOTES_PART.replaceAll('\\1', '\\2')})*(?=,|$)`)

/** Search query for `text`, '' without a word in it */
export function notesQuery(text: string): string {
  return text
    .replace(/["\\*]/g, ' ')
    .split(/\s+/)
    .filter((w) => /[\p{L}\p{N}]/u.test(w))
    .map((w) => {
      // words with signs inside and scripts without spaces are looked for as they stand
      const plain = /^[\p{L}\p{N}]+$/u.test(w) && !/[\p{sc=Han}\p{sc=Hiragana}\p{sc=Katakana}\p{sc=Hangul}]/u.test(w)
      const q = plain ? w : `"${w}"`
      const start = plain ? '*' : ''
      return `(title:${q}${start} OR content:${q}${start} OR notes.note:${q})`
    })
    .join(' AND ')
}

/** Splits off the part written by `notesQuery` */
function splitNotes(value: string): { notes: string; rest: string } {
  const own = NOTES_QUERY.exec(value)?.[0] ?? ''
  return { notes: own, rest: own ? value.slice(own.length).replace(/^,/, '') : value }
}

/** Text of the search in title, text and notes; '' = no such search */
export function getNotesText(rules: FilterRule[]): string {
  return [...splitQuery(rules).notes.matchAll(/notes\.note:("[^"]+"|[^\s"]+)\)/g)].map((m) => m[1].replaceAll('"', '')).join(' ')
}
export const setNotesText = (rules: FilterRule[], text: string): FilterRule[] => joinQuery(rules, { ...splitQuery(rules), notes: notesQuery(text) })

/** Parts of the search query: the relative dates of the menu, everything else is text of the user */
function splitQuery(rules: FilterRule[]): { created: string | null; added: string | null; notes: string; text: string } {
  const out = { created: null as string | null, added: null as string | null, notes: '', text: '' }
  const text: string[] = []
  for (const r of rules) {
    if (r.rule_type !== FILTER_FULLTEXT_QUERY || !r.value) continue
    const { notes, rest } = splitNotes(r.value)
    out.notes ||= notes
    for (const part of rest ? rest.split(',') : []) {
      const m = /^\s*(created|added):(.+?)\s*$/.exec(part)
      const kind = m?.[1] as DateKind | undefined
      if (kind && out[kind] === null && RELATIVE_DATES.some((x) => x.q === m![2])) out[kind] = m![2]
      else text.push(part)
    }
  }
  out.text = text.join(',')
  return out
}

function joinQuery(rules: FilterRule[], q: { created: string | null; added: string | null; notes: string; text: string }): FilterRule[] {
  const value = [q.notes, q.text.trim(), q.created && `created:${q.created}`, q.added && `added:${q.added}`].filter(Boolean).join(',')
  const rest = without(rules, FILTER_FULLTEXT_QUERY)
  // the server takes either a search query or "similar to", not both
  return value ? [...without(rest, FILTER_FULLTEXT_MORELIKE), { rule_type: FILTER_FULLTEXT_QUERY, value }] : rest
}

export interface DateFilter {
  from: string
  to: string
  /** one of RELATIVE_DATES (`q`) */
  relative: string | null
}

export function getDateFilter(rules: FilterRule[], kind: DateKind): DateFilter {
  const v = (t: number) => rules.find((r) => r.rule_type === t)?.value ?? ''
  return { from: v(DATE_RULES[kind].from), to: v(DATE_RULES[kind].to), relative: splitQuery(rules)[kind] }
}

/** A relative date replaces from/to and the other way round */
export function setDateFilter(rules: FilterRule[], kind: DateKind, next: Partial<DateFilter>): FilterRule[] {
  const cur = getDateFilter(rules, kind)
  const f = next.relative ? { from: '', to: '', relative: next.relative } : { ...cur, relative: null, ...next }
  const r = DATE_RULES[kind]
  let out = without(rules, r.from, r.to)
  if (cur.relative !== f.relative) out = joinQuery(out, { ...splitQuery(rules), [kind]: f.relative })
  if (f.from) out = [...out, { rule_type: r.from, value: f.from }]
  if (f.to) out = [...out, { rule_type: r.to, value: f.to }]
  return out
}

// ---- Advanced search, similar documents, serial number, duplicates ------------------------------------

export const getAdvanced = (rules: FilterRule[]): string => splitQuery(rules).text
export const setAdvanced = (rules: FilterRule[], text: string): FilterRule[] => joinQuery(rules, { ...splitQuery(rules), text })

export function getMoreLike(rules: FilterRule[]): number | null {
  const v = rules.find((r) => r.rule_type === FILTER_FULLTEXT_MORELIKE)?.value
  return v ? +v : null
}
export const clearMoreLike = (rules: FilterRule[]) => without(rules, FILTER_FULLTEXT_MORELIKE)

/** Rule for "similar to this document" (starts a list of its own, sorted by relevance) */
export const moreLikeRules = (id: number): FilterRule[] => [{ rule_type: FILTER_FULLTEXT_MORELIKE, value: String(id) }]

/** Rules the server cannot combine with "similar to": text searches */
export const isTextSearch = (r: FilterRule) => [FILTER_SIMPLE_TEXT, FILTER_TITLE_CONTENT, FILTER_SIMPLE_TITLE, FILTER_FULLTEXT_QUERY].includes(r.rule_type)

export type AsnMode = 'any' | 'eq' | 'gt' | 'lt' | 'empty' | 'set'
export interface AsnFilter {
  mode: AsnMode
  value: string
}
const ASN_VALUE: Partial<Record<AsnMode, number>> = { eq: FILTER_ASN, gt: FILTER_ASN_GT, lt: FILTER_ASN_LT }
const ASN_RULES = [FILTER_ASN, FILTER_ASN_GT, FILTER_ASN_LT, FILTER_ASN_ISNULL]

export function getAsn(rules: FilterRule[]): AsnFilter {
  for (const r of rules) {
    if (r.rule_type === FILTER_ASN_ISNULL) return { mode: r.value === 'false' || r.value === '0' ? 'set' : 'empty', value: '' }
    for (const m of ['eq', 'gt', 'lt'] as const) if (r.rule_type === ASN_VALUE[m] && r.value) return { mode: m, value: r.value }
  }
  return { mode: 'any', value: '' }
}

export function setAsn(rules: FilterRule[], f: AsnFilter): FilterRule[] {
  const rest = without(rules, ...ASN_RULES)
  if (f.mode === 'empty' || f.mode === 'set') return [...rest, { rule_type: FILTER_ASN_ISNULL, value: String(f.mode === 'empty') }]
  const type = ASN_VALUE[f.mode]
  return type !== undefined && /^\d+$/.test(f.value.trim()) ? [...rest, { rule_type: type, value: f.value.trim() }] : rest
}

/** true = only with duplicates, false = only without, null = both */
export function getDuplicates(rules: FilterRule[]): boolean | null {
  const r = rules.find((x) => x.rule_type === FILTER_HAS_DUPLICATES)
  return r ? !(r.value === 'false' || r.value === '0') : null
}
export function setDuplicates(rules: FilterRule[], v: boolean | null): FilterRule[] {
  const rest = without(rules, FILTER_HAS_DUPLICATES)
  return v === null ? rest : [...rest, { rule_type: FILTER_HAS_DUPLICATES, value: String(v) }]
}

/** Number of set filters behind the "More" button */
export const moreCount = (rules: FilterRule[]) => (getAsn(rules).mode !== 'any' ? 1 : 0) + (getDuplicates(rules) !== null ? 1 : 0) + (getAdvanced(rules) ? 1 : 0)

/** Rule types the bar shows through this module */
export const EXTRA_RULES = new Set<number>([
  ...Object.values(EXCLUDE_RULES),
  FILTER_HAS_TAGS_ANY,
  FILTER_ADDED_FROM,
  FILTER_ADDED_TO,
  FILTER_FULLTEXT_QUERY,
  FILTER_FULLTEXT_MORELIKE,
  FILTER_HAS_DUPLICATES,
  ...ASN_RULES,
])
