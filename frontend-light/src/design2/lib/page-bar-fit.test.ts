import { describe, expect, it } from 'vitest'
import { fitsBeside, isShort, MAX_CHARS } from './page-bar-fit'

describe('text in the title bar', () => {
  it('counts the text without its HTML tags', () => {
    expect(isShort('<strong>' + 'a'.repeat(MAX_CHARS) + '</strong>')).toBe(true)
    expect(isShort('a'.repeat(MAX_CHARS + 1))).toBe(false)
  })
  it('needs room for the name, the actions, the gaps and some air', () => {
    expect(fitsBeside(1000, 300, [100, 400], 8)).toBe(true)
    expect(fitsBeside(832, 300, [100, 400], 8)).toBe(true)
    expect(fitsBeside(831, 300, [100, 400], 8)).toBe(false)
  })
  it('stays off before the layout is known', () => {
    expect(fitsBeside(0, 0, [], 8)).toBe(false)
  })
})
