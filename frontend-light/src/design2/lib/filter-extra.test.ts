// Further filters (filter-extra.ts), field queries, columns, field values, search marks and suggestions of the workspace.
import { describe, expect, it } from 'vitest'
import { FILTER_ASN_ISNULL, FILTER_FULLTEXT_QUERY, FILTER_HAS_TAGS_ALL, FILTER_HAS_TAGS_ANY, FILTER_SIMPLE_TEXT } from '../../lib/filter-rule-type'
import { RELATIVE_DATE_QUERYSTRINGS } from '../../lib/filter-editor/filter-editor-state'
import { RELATIVE_DATES, getAdvanced, getAsn, getDateFilter, getDuplicates, getExcluded, getMoreLike, getTagMode, moreCount, moreLikeRules, setAdvanced, setAsn, setDateFilter, setDuplicates, setExcluded, setTagMode } from './filter-extra'
import { activeFilterCount, completeCfQuery, queryFieldIds, remainingRules } from './filterbar'
import { clearObjects, getObjects, queryFromState, stateFromQuery } from './filters'
import { cleanColumns, columnField, columnSort, DEFAULT_COLUMNS, moveColumn, toggleColumn } from './list-columns'
import { fieldText } from './field-value'
import { markWords, searchWords } from './mark'
import { openSuggestions } from './suggest'

const viaUrl = (rules: any[]) => stateFromQuery(queryFromState({ rules, sortField: 'created', sortReverse: true })).rules

describe('excluded objects and tags', () => {
  it('excludes per kind, through the URL', () => {
    const r = viaUrl(setExcluded(setExcluded([], 'tags', [2, 3]), 'correspondent', [5]))
    expect(getExcluded(r, 'tags')).toEqual([2, 3])
    expect(getExcluded(r, 'correspondent')).toEqual([5])
    expect(setExcluded(setExcluded(r, 'tags', []), 'correspondent', [])).toEqual([])
  })
  it('all or any of the tags', () => {
    const all = [{ rule_type: FILTER_HAS_TAGS_ALL, value: '1' }, { rule_type: FILTER_HAS_TAGS_ALL, value: '2' }]
    const any = viaUrl(setTagMode(all, 'any'))
    expect(any.every((r) => r.rule_type === FILTER_HAS_TAGS_ANY)).toBe(true)
    expect([getTagMode(all), getTagMode(any)]).toEqual(['all', 'any'])
    expect(getObjects(any, 'tags')).toEqual([1, 2])
    expect(clearObjects(any, 'tags')).toEqual([])
  })
})

describe('dates', () => {
  it('has the relative dates of the classic interface in its notation', () => {
    const classic = RELATIVE_DATE_QUERYSTRINGS.map((x) => (x.isRange ? `[${x.dateQuery}]` : `"${x.dateQuery}"`))
    expect(RELATIVE_DATES.map((x) => x.q).sort()).toEqual([...classic].sort())
  })
  it('relative replaces from/to and the other way round, per date', () => {
    let r = setDateFilter([], 'created', { from: '2026-01-01', to: '2026-02-01' })
    r = setDateFilter(r, 'created', { relative: '[-1 month to now]' })
    r = setDateFilter(r, 'added', { relative: '"today"' })
    expect(r).toEqual([{ rule_type: FILTER_FULLTEXT_QUERY, value: 'created:[-1 month to now],added:"today"' }])
    expect(getDateFilter(viaUrl(r), 'added')).toEqual({ from: '', to: '', relative: '"today"' })
    r = setDateFilter(r, 'added', { from: '2026-03-01' })
    expect(getDateFilter(r, 'created').relative).toBe('[-1 month to now]')
    expect(getDateFilter(r, 'added')).toEqual({ from: '2026-03-01', to: '', relative: null })
    expect(setDateFilter(setDateFilter(r, 'created', { relative: null }), 'added', { from: '' })).toEqual([])
  })
  it('keeps the text of the advanced search', () => {
    let r = setAdvanced(setDateFilter([], 'created', { relative: '"this year"' }), 'type:invoice AND a,b')
    expect(getAdvanced(r)).toBe('type:invoice AND a,b')
    expect(getDateFilter(r, 'created').relative).toBe('"this year"')
    r = setDateFilter(r, 'created', { relative: null })
    expect(r).toEqual([{ rule_type: FILTER_FULLTEXT_QUERY, value: 'type:invoice AND a,b' }])
    // a date the menu does not know stays text
    expect(getAdvanced([{ rule_type: FILTER_FULLTEXT_QUERY, value: 'created:[-9 day to now]' }])).toBe('created:[-9 day to now]')
  })
})

describe('serial number, duplicates, similar', () => {
  it('serial number: every mode reads back; without a number no rule', () => {
    for (const mode of ['eq', 'gt', 'lt'] as const) expect(getAsn(viaUrl(setAsn([], { mode, value: '7' })))).toEqual({ mode, value: '7' })
    for (const mode of ['empty', 'set'] as const) expect(getAsn(viaUrl(setAsn([], { mode, value: '' })))).toEqual({ mode, value: '' })
    expect(setAsn([{ rule_type: FILTER_ASN_ISNULL, value: 'true' }], { mode: 'eq', value: '' })).toEqual([])
  })
  it('duplicates: with, without, both', () => {
    expect([true, false, null].map((v) => getDuplicates(viaUrl(setDuplicates([], v))))).toEqual([true, false, null])
  })
  it('a search query ends "similar to", which the server does not combine', () => {
    expect(getMoreLike(viaUrl(moreLikeRules(4)))).toBe(4)
    expect(getMoreLike(setAdvanced(moreLikeRules(4), 'x'))).toBe(null)
  })
  it('counts them and leaves no rest', () => {
    const r = setDuplicates(setAsn(setAdvanced(setExcluded(setDateFilter([], 'added', { from: '2026-01-01' }), 'tags', [1]), 'x'), { mode: 'set', value: '' }), true)
    expect(moreCount(r)).toBe(3)
    expect(remainingRules(r)).toEqual([])
    expect(activeFilterCount(r, 1)).toBe(5)
  })
})

describe('field queries', () => {
  it('conditions without a value do not filter yet', () => {
    expect(completeCfQuery('["AND",[[1,"exact",""],[2,"gt",5],[3,"exists",true],[4,"exact",false]]]')).toBe('["AND",[[2,"gt",5],[3,"exists",true],[4,"exact",false]]]')
    expect(completeCfQuery('["AND",[[1,"exact",""]]]')).toBe(null)
    expect(completeCfQuery('["NOT",[1,"exact","x"]]')).toBe('["NOT",[1,"exact","x"]]')
    expect(completeCfQuery('{')).toBe(null)
  })
  it('finds the fields, also nested', () => {
    expect(queryFieldIds('["OR",[["AND",[[3,"exists",true],[1,"gt",2]]],[3,"exact","x"]]]')).toEqual([3, 1])
    expect(queryFieldIds('kaputt')).toEqual([])
  })
})

describe('table columns', () => {
  it('drops unknown ones, keeps the order, never empty', () => {
    expect(cleanColumns(['custom_field_2', 'title', 'custom_field_9', 'x', 'title'], [2])).toEqual(['custom_field_2', 'title'])
    expect(cleanColumns(null, [])).toEqual(DEFAULT_COLUMNS)
    expect(toggleColumn(['title'], 'title')).toEqual(['title'])
    expect(toggleColumn(['title'], 'asn')).toEqual(['title', 'asn'])
    expect(moveColumn(['a', 'b', 'c'], 'c', -1)).toEqual(['a', 'c', 'b'])
    expect(moveColumn(['a', 'b'], 'a', -1)).toEqual(['a', 'b'])
  })
  it('sort fields', () => {
    expect([columnSort('correspondent'), columnSort('tag'), columnSort('custom_field_3'), columnField('custom_field_3'), columnField('title')]).toEqual(['correspondent__name', null, 'custom_field_3', 3, null])
  })
  it('values of custom fields', () => {
    const o = { locale: 'en-US', yes: 'Yes', no: 'No', title: (id: number) => `Doc ${id}` }
    expect(fieldText({ data_type: 'monetary' }, 'USD67.06', o)).toBe('$67.06')
    expect(fieldText({ data_type: 'monetary' }, '12.5', o)).toBe('12.5')
    expect(fieldText({ data_type: 'boolean' }, false, o)).toBe('No')
    expect(fieldText({ data_type: 'date' }, '2026-12-04', o)).toBe('Dec 4, 2026')
    expect(fieldText({ data_type: 'documentlink' }, [2, 3], o)).toBe('Doc 2, Doc 3')
    expect(fieldText({ data_type: 'select', extra_data: { select_options: [{ id: 'a', label: 'Open' }] } }, 'a', o)).toBe('Open')
    expect(fieldText({ data_type: 'string' }, null, o)).toBe('')
  })
})

describe('search marks', () => {
  it('marks words of the simple search inside a title', () => {
    const w = searchWords([{ rule_type: FILTER_SIMPLE_TEXT, value: '"Water" bill, a' }])
    expect(w).toEqual(['water', 'bill'])
    expect(markWords('Water bills (Q3)', w)).toEqual([{ s: 'Water', hit: true }, { s: ' ', hit: false }, { s: 'bill', hit: true }, { s: 's (Q3)', hit: false }])
    expect(markWords('a+b', ['+b'])).toEqual([{ s: 'a', hit: false }, { s: '+b', hit: true }])
    expect(markWords('x', [])).toEqual([{ s: 'x', hit: false }])
  })
})

it('suggestions: only what is not set yet and known', () => {
  const known = { tags: (id: number) => id !== 9, correspondents: () => true, document_types: () => true, storage_paths: () => true }
  const s = { tags: [1, 2, 9], correspondents: [4], document_types: [5], dates: ['2026-01-02', '2026-01-03', '2026-01-03'] }
  expect(openSuggestions(s, { tags: [1], correspondent: 4, document_type: null, storage_path: null, created: '2026-01-02' }, known)).toEqual({
    tags: [2],
    correspondents: [],
    document_types: [5],
    storage_paths: [],
    dates: ['2026-01-03'],
  })
  expect(openSuggestions(null, { tags: [], correspondent: null, document_type: null, storage_path: null, created: '' }, known).tags).toEqual([])
})
