// Bursts of triggers (e.g. one "consumption finished" event per imported file) → at most one request in flight
// plus one follow-up: a trigger that arrives while a run is active is remembered and answered by exactly one
// further run after it, so the last state is always loaded without one request per event.
export interface Coalesced {
  (): void
  /** No further runs (component destroyed); a run already in flight finishes on its own. */
  cancel(): void
}

export function coalesced(run: () => Promise<unknown>): Coalesced {
  let running = false
  let again = false
  let stopped = false
  const go = (() => {
    if (stopped) return
    if (running) {
      again = true
      return
    }
    running = true
    let p: Promise<unknown>
    try {
      p = Promise.resolve(run())
    } catch (e) {
      p = Promise.reject(e)
    }
    p.catch(() => {}).then(() => {
      running = false
      if (again && !stopped) {
        again = false
        go()
      }
    })
  }) as Coalesced
  go.cancel = () => {
    stopped = true
    again = false
  }
  return go
}
