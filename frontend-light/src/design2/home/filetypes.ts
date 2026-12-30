// Rows of the "File types" component: from `document_file_type_counts` of GET /api/statistics/. Pure (Vitest).
import { fileTypeExtension, fileTypeName, type DocumentFileType } from '../../components/dashboard/widgets/statistics-widget/mime-names'

export interface FileTypeRow {
  /** null = all remaining types together */
  mime: string | null
  label: string
  name: string
  count: number
  /** 0..1 of all documents */
  share: number
}

/** Largest first; more than `max` rows → the tail becomes "Other" (never an "Other" with a single type in it) */
export function fileTypeRows(counts: DocumentFileType[] | undefined, other: string, max = 6): FileTypeRow[] {
  const all = (counts ?? []).filter((c) => c.mime_type_count > 0).sort((a, b) => b.mime_type_count - a.mime_type_count)
  const total = all.reduce((n, c) => n + c.mime_type_count, 0)
  const head = all.length > max ? all.slice(0, max - 1) : all
  const tail = all.slice(head.length)
  const rows: FileTypeRow[] = head.map((c) => ({
    mime: c.mime_type,
    label: fileTypeExtension(c.mime_type),
    name: fileTypeName(c.mime_type),
    count: c.mime_type_count,
    share: c.mime_type_count / total,
  }))
  if (tail.length) {
    const count = tail.reduce((n, c) => n + c.mime_type_count, 0)
    rows.push({ mime: null, label: other, name: tail.map((c) => fileTypeExtension(c.mime_type)).join(', '), count, share: count / total })
  }
  return rows
}

/** Ring segments (circle with pathLength 100): start and length in percent, `gap` separates neighbors, tiny parts stay visible */
export function donutSegments(shares: number[], gap = 0.8, min = 0.6): { start: number; len: number }[] {
  let at = 0
  return shares.map((s) => {
    const start = at
    at += s * 100
    return shares.length === 1 ? { start: 0, len: 100 } : { start, len: Math.max(min, s * 100 - gap) }
  })
}
