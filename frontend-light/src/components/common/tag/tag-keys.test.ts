// PR-334: a focused filter tag is operated with Enter/Space (one activation per key press).
import { describe, expect, it } from 'vitest'
import { isActivationKey } from './tag-keys'

describe('isActivationKey', () => {
  it('Enter and Space activate', () => {
    expect(isActivationKey({ key: 'Enter' })).toBe(true)
    expect(isActivationKey({ key: ' ' })).toBe(true)
  })
  it('other keys, modifiers and key repeat do not', () => {
    expect(isActivationKey({ key: 'a' })).toBe(false)
    expect(isActivationKey({ key: 'Tab' })).toBe(false)
    expect(isActivationKey({ key: 'Enter', ctrlKey: true })).toBe(false)
    expect(isActivationKey({ key: 'Enter', repeat: true })).toBe(false)
    expect(isActivationKey({ key: 'Enter', isComposing: true })).toBe(false)
  })
})
