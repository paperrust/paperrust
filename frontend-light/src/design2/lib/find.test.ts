import { describe, expect, it } from 'vitest'
import { findAll, markedWords, snippet } from './find'
import { getAdvanced, getDateFilter, getNotesText, moreCount, notesQuery, setAdvanced, setDateFilter } from './filter-extra'
import { getText, queryFromState, setText, stateFromQuery } from './filters'
import { searchWords } from './mark'
import { KeyInterpreter } from './keys'

const viaUrl = (rules: any[]) => stateFromQuery(queryFromState({ rules, sortField: 'created', sortReverse: true })).rules

describe('find in a text', () => {
  it('ignores case, accents and line breaks', () => {
    expect(findAll('Müller und\nSohn, MULLER', ['muller'])).toEqual([{ start: 0, end: 6 }, { start: 17, end: 23 }])
    expect(findAll('Müller und\nSohn', ['und sohn'])).toEqual([{ start: 7, end: 15 }])
    expect(findAll('1.5 and 125', ['1.5', ' '])).toEqual([{ start: 0, end: 3 }])
    expect(findAll('x', [''])).toEqual([])
  })
  it('snippet and words marked by the server', () => {
    expect(snippet('aaaa bbbb cccc dddd', ['cccc'], 3)).toBe('…bb cccc dd…')
    expect(markedWords('Meter <b>read</b> <b>Read</b> <b>by</b>')).toEqual(['read', 'by'])
  })
  it('Ctrl+F, also while typing', () => {
    expect(new KeyInterpreter().interpret({ key: 'f', ctrlKey: true }, true)).toBe('find')
    expect(new KeyInterpreter().interpret({ key: 'f' }, false)).toBeNull()
  })
})

describe('search notes too', () => {
  it('goes through the URL and back', () => {
    const r = viaUrl(setText([], 'water "1,150.00" --', true))
    expect(r).toHaveLength(1)
    expect(getText(r)).toBe('water 1,150.00')
    expect(getAdvanced(r)).toBe('')
    expect(moreCount(r)).toBe(0)
    expect(searchWords(r)).toEqual(['water', '1,150.00'])
  })
  it('stands beside a date and an advanced search', () => {
    let r = setDateFilter(setAdvanced([], 'type:invoice'), 'created', { from: '', to: '', relative: '[-1 week to now]' })
    r = viaUrl(setText(r, 'garage bill', true))
    expect(r).toHaveLength(1)
    expect([getText(r), getAdvanced(r), getDateFilter(r, 'created').relative]).toEqual(['garage bill', 'type:invoice', '[-1 week to now]'])
    const plain = setText(r, 'garage')
    expect([getText(plain), getNotesText(plain), getAdvanced(plain)]).toEqual(['garage', '', 'type:invoice'])
    expect(getText(setText(r, ''))).toBe('')
  })
  it('query of the user stays his own', () => {
    expect(getNotesText(setAdvanced([], 'notes.note:garage'))).toBe('')
    expect(notesQuery('日本')).toBe('(title:"日本" OR content:"日本" OR notes.note:"日本")')
  })
})
