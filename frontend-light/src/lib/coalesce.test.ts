// PR-386: a burst of "import finished" events must not start one list request per event.
import { describe, expect, it } from 'vitest'
import { coalesced } from './coalesce'

const tick = () => new Promise((r) => setTimeout(r, 0))

describe('coalesced', () => {
  it('logs at most one running request and one follow-up for a burst, and ends on the latest state', async () => {
    const log: number[] = []
    const release: (() => void)[] = []
    let state = 0
    let seen = -1
    const refresh = coalesced(() => {
      const at = state
      log.push(at)
      return new Promise<void>((r) =>
        release.push(() => {
          seen = at
          r()
        }),
      )
    })
    refresh()
    for (let i = 0; i < 20; i++) {
      state++
      refresh()
    }
    expect(log).toEqual([0]) // 20 events while the first request runs: nothing else started
    release.shift()!()
    await tick()
    expect(log).toEqual([0, 20]) // exactly one follow-up, with the state after the last event
    release.shift()!()
    await tick()
    expect(log.length).toBe(2)
    expect(seen).toBe(20)
    refresh() // idle again: the next event starts a request right away
    expect(log.length).toBe(3)
  })
  it('keeps working after a failed run and stops after cancel', async () => {
    let n = 0
    const refresh = coalesced(() => (n++ === 0 ? Promise.reject(new Error('x')) : Promise.resolve()))
    refresh()
    await tick()
    refresh()
    await tick()
    expect(n).toBe(2)
    refresh.cancel()
    refresh()
    expect(n).toBe(2)
  })
})
