// Columns of the table view: the same field ids as the classic table and as `display_fields` of a saved view. Pure functions.
import { msg } from '../../lib/i18n'

/** Column id → name and sort field of the list (null = not sortable) */
export const COLUMNS: Record<string, { name: string; sort: string | null }> = {
  title: { name: msg('common.title'), sort: 'title' },
  created: { name: msg('common.created'), sort: 'created' },
  added: { name: msg('common.added'), sort: 'added' },
  tag: { name: msg('common.tags'), sort: null },
  correspondent: { name: msg('common.correspondent'), sort: 'correspondent__name' },
  documenttype: { name: msg('common.document_type'), sort: 'document_type__name' },
  storagepath: { name: msg('common.storage_path'), sort: 'storage_path__name' },
  note: { name: msg('common.notes'), sort: 'num_notes' },
  owner: { name: msg('common.owner'), sort: 'owner' },
  shared: { name: msg('common.shared'), sort: null },
  asn: { name: msg('common.asn'), sort: 'archive_serial_number' },
  pagecount: { name: msg('common.pages'), sort: 'page_count' },
}
export const DEFAULT_COLUMNS = ['title', 'created', 'correspondent', 'documenttype', 'tag']

export const fieldColumn = (id: number) => `custom_field_${id}`
/** Id of the custom field of a column, null for the others */
export function columnField(col: string): number | null {
  const m = /^custom_field_(\d+)$/.exec(col)
  return m ? +m[1] : null
}
export const columnSort = (col: string): string | null => (columnField(col) !== null ? col : (COLUMNS[col]?.sort ?? null))

/** Known columns in the given order; without any the default ones */
export function cleanColumns(cols: unknown, fieldIds: number[]): string[] {
  const ok = (c: unknown): c is string => typeof c === 'string' && (c in COLUMNS || fieldIds.includes(columnField(c) ?? -1))
  const out = Array.isArray(cols) ? [...new Set(cols.filter(ok))] : []
  return out.length ? out : [...DEFAULT_COLUMNS]
}

export function toggleColumn(cols: string[], col: string): string[] {
  if (!cols.includes(col)) return [...cols, col]
  return cols.length > 1 ? cols.filter((c) => c !== col) : cols
}

export function moveColumn(cols: string[], col: string, d: 1 | -1): string[] {
  const i = cols.indexOf(col)
  const j = i + d
  if (i < 0 || j < 0 || j >= cols.length) return cols
  const out = [...cols]
  ;[out[i], out[j]] = [out[j], out[i]]
  return out
}
