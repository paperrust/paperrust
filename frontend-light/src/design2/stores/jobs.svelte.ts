// Running, waiting, failed and recently finished background jobs for the top bar. The server has no push channel for jobs
// (the websocket only reports documents being consumed), so it is asked: often while something runs or the list is
// open, rarely otherwise, not at all while the page is hidden.
import { api } from '../../api/client'
import type { Paged } from '../../api/v1'
import { buttonPips, groupFailed, recentJobs, sortActive, type Job } from '../lib/jobs'

const BUSY_MS = 2000
const IDLE_MS = 10000
const FAILED = '/api/tasks/?acknowledged=false&status=failure&status=revoked&page=1&page_size='

class JobsState {
  active = $state.raw<Job[]>([])
  recent = $state.raw<Job[]>([])
  /** Failed or cancelled and not dismissed yet */
  failures = $state.raw<ReturnType<typeof groupFailed>>([])
  failureCount = $state(0)
  /** Time of the last answer: durations are counted from here */
  now = $state(Date.now())
  loaded = $state(false)
  failed = $state(false)
  /** For the button */
  readonly pips = $derived(buttonPips(this.active.length, this.failureCount, this.failed))
  private open = false
  private timer: ReturnType<typeof setTimeout> | undefined
  private running = false
  private again = false
  private started = false

  /** Start asking; returns the function that ends it */
  start() {
    this.started = true
    const visible = () => (document.hidden ? clearTimeout(this.timer) : this.poke())
    document.addEventListener('visibilitychange', visible)
    this.poke()
    return () => {
      this.started = false
      clearTimeout(this.timer)
      document.removeEventListener('visibilitychange', visible)
    }
  }

  setOpen(open: boolean) {
    this.open = open
    if (open) this.poke()
  }

  /** Ask now (something was just started, the list was opened) */
  poke() {
    if (!this.started) return
    if (this.running) this.again = true
    else void this.refresh()
  }

  /** Is this job in the user's list? A document of somebody else can be visible without its job being so */
  async lists(taskId: string | null): Promise<boolean> {
    if (!this.started || !taskId) return false
    try {
      return (await api.get<Paged<Job>>(`/api/tasks/?task_id=${encodeURIComponent(taskId)}&page=1&page_size=1`)).count > 0
    } catch {
      return false
    }
  }

  /** Mark failed jobs as dismissed (they stay in the database); without ids: all of them */
  async dismiss(ids?: number[]) {
    if (!ids) {
      // not `all: true`: that would also dismiss running jobs, whose failure would then go unnoticed.
      // What was still running at the last answer has not been seen as failed yet and stays.
      const unseen = new Set(this.active.map((j) => j.id))
      const all = await api.get<Paged<Job>>(FAILED + '100000')
      ids = all.results.map((j) => j.id).filter((id) => !unseen.has(id))
    }
    if (ids.length) await api.request('POST', '/api/tasks/acknowledge/', { tasks: ids })
    this.poke()
  }

  private async refresh() {
    clearTimeout(this.timer)
    this.running = true
    try {
      const [active, counts, bad, done] = await Promise.all([
        api.get<Job[]>('/api/tasks/active/'),
        api.taskStatusCounts(),
        this.open ? api.get<Paged<Job>>(FAILED + '100') : null,
        this.open ? api.get<Paged<Job>>('/api/tasks/?status=success&page=1&page_size=50') : null,
      ])
      this.active = sortActive(active)
      this.failureCount = counts.needs_attention
      if (bad && done) {
        this.failures = groupFailed(bad.results)
        this.recent = recentJobs(done.results)
        this.loaded = true
      }
      this.failed = false
    } catch {
      this.failed = true
    }
    this.now = Date.now()
    this.running = false
    if (!this.started || document.hidden) return
    if (this.again) {
      this.again = false
      void this.refresh()
    } else this.timer = setTimeout(() => this.refresh(), !this.failed && (this.open || this.active.length) ? BUSY_MS : IDLE_MS)
  }
}

export const jobs = new JobsState()
