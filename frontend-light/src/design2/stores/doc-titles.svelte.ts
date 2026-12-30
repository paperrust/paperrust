// Titles of documents that are only known by their id (document links, "similar to", duplicates): asked for once, in groups.
import { api } from '../../api/client'

class DocTitles {
  private known = $state<Record<number, string>>({})
  private asked = new Set<number>()
  private queue: number[] = []

  /** Title, or `#id` until it is known (or if the document cannot be seen) */
  get(id: number): string {
    return this.known[id] ?? `#${id}`
  }

  set(id: number, title: string) {
    this.known[id] = title
  }

  ensure(ids: number[]) {
    const missing = ids.filter((id) => !this.asked.has(id))
    if (!missing.length) return
    for (const id of missing) this.asked.add(id)
    if (!this.queue.length) queueMicrotask(() => void this.load())
    this.queue.push(...missing)
  }

  private async load() {
    const ids = this.queue
    this.queue = []
    try {
      const r = await api.get<{ results: { id: number; title: string }[] }>(`/api/documents/?id__in=${ids.join(',')}&fields=id,title&page_size=${ids.length}`)
      for (const d of r.results) this.known[d.id] = d.title
    } catch {
      for (const id of ids) this.asked.delete(id)
    }
  }
}

export const docTitles = new DocTitles()
