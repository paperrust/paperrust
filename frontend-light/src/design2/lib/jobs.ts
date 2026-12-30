// Background jobs of the top bar (docs/DESIGN2.md §4.1). Pure logic; polling: stores/jobs.svelte.ts.
import type { PaperlessTask } from '../../components/admin/tasks/tasks'

/** Task of `/api/tasks/` (API version 10) */
export interface Job extends PaperlessTask {
  date_started?: string | null
  date_done?: string | null
}

export const isRunning = (j: Job) => j.status === 'started'
export const isFailed = (j: Job) => j.status === 'failure' || j.status === 'revoked'

/** Running first (longest at the top), then the waiting ones in the order they were queued */
export function sortActive(list: Job[]): Job[] {
  const at = (j: Job) => Date.parse((isRunning(j) && j.date_started) || j.date_created || '') || 0
  return [...list].sort((a, b) => Number(isRunning(b)) - Number(isRunning(a)) || at(a) - at(b) || a.id - b.id)
}

const kind = (j: Job) => (j.trigger_source === 'scheduled' ? j.task_type : `#${j.id}`)

/** The latest `n` jobs that went well. Jobs of the timetable come every few minutes: only the latest of each kind, so they do not push the rest out */
export function recentJobs(list: Job[], n = 5): Job[] {
  const seen = new Set<string>()
  return list.filter((j) => !seen.has(kind(j)) && !!seen.add(kind(j))).slice(0, n)
}

/** Failed jobs, latest first; one of the timetable that keeps failing is one entry (latest job, ids of all) */
export function groupFailed(list: Job[]): { job: Job; ids: number[] }[] {
  const groups = new Map<string, { job: Job; ids: number[] }>()
  for (const job of list) {
    const g = groups.get(kind(job))
    if (g) g.ids.push(job.id)
    else groups.set(kind(job), { job, ids: [job.id] })
  }
  return [...groups.values()]
}

export type PipState = 'running' | 'ok' | 'failed' | 'waiting' | 'unknown'
/** Pips on the jobs button: none when all is well, running and failed side by side */
export function buttonPips(active: number, failed: number, unreachable: boolean): PipState[] {
  if (unreachable) return ['unknown']
  return [...(active ? (['running'] as const) : []), ...(failed ? (['failed'] as const) : [])]
}

/** Milliseconds as one rounded unit ("12 sec", "3 min", "2 hr") in the UI language */
export function duration(ms: number, locale: string): string {
  const s = Math.max(0, Math.round(ms / 1000))
  const [v, unit] = s < 60 ? [s, 'second'] : s < 3600 ? [Math.floor(s / 60), 'minute'] : s < 86400 ? [Math.floor(s / 3600), 'hour'] : [Math.floor(s / 86400), 'day']
  return new Intl.NumberFormat(locale, { style: 'unit', unit: unit as string, unitDisplay: 'short' }).format(v as number)
}
