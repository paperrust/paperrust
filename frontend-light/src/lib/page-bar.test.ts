import { describe, expect, it } from 'vitest'
import { PageBarSlot } from './page-bar.svelte'

describe('PageBarSlot', () => {
  it('is empty again after the page is gone', () => {
    const s = new PageBarSlot()
    const leave = s.fill({ title: 'Tags' })
    expect(s.content?.title).toBe('Tags')
    leave()
    expect(s.content).toBeNull()
  })
  it('keeps the next page if the previous one leaves later', () => {
    const s = new PageBarSlot()
    const leave = s.fill({ title: 'Tags' })
    s.fill({ title: 'Trash' })
    leave()
    expect(s.content?.title).toBe('Trash')
  })
})
