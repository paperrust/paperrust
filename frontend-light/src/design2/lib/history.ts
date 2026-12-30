// Entries of the history (audit log) as text: shown in the tab and searched by the find box.
import type { AuditLogEntry } from '../../api/v1'
import { msg, t } from '../../lib/i18n'
import { data } from '../../stores/data.svelte'

const ACTIONS: Record<string, string> = { create: msg('common.created'), update: msg('m.workspace.changed'), delete: msg('m.workspace.deleted') }
const fmt = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' })

export const historyAction = (e: AuditLogEntry) => t(ACTIONS[e.action] ?? e.action)
export const historyWhen = (e: AuditLogEntry) => fmt.format(new Date(e.timestamp)) + (e.actor ? ` · ${e.actor.username}` : '')

function value(field: string, v: unknown): string {
  if (v == null || v === 'None') return '–'
  const n = Number(v)
  if (field === 'correspondent') return data.correspondents.get(n)?.name ?? String(v)
  if (field === 'document_type') return data.documentTypes.get(n)?.name ?? String(v)
  if (field === 'storage_path') return data.storagePaths.get(n)?.name ?? String(v)
  if (field === 'tags' && Array.isArray(v)) return v.map((x) => data.tags.get(Number(x))?.name ?? String(x)).join(', ') || '–'
  if (typeof v === 'object') return JSON.stringify(v)
  return String(v)
}

export function historyChanges(e: AuditLogEntry): [string, string][] {
  const out: [string, string][] = []
  for (const [k, v] of Object.entries(e.changes ?? {})) {
    if (Array.isArray(v) && v.length === 2) out.push([k, `${value(k, v[0])} → ${value(k, v[1])}`])
    else if (v && typeof v === 'object' && 'objects' in (v as any)) out.push([k, `${(v as any).operation ?? ''} ${((v as any).objects ?? []).join(', ')}`])
    else out.push([k, value(k, v)])
  }
  return out
}

/** Everything the tab shows of an entry */
export const historyText = (e: AuditLogEntry): string => [historyAction(e), historyWhen(e), ...historyChanges(e).flat()].join('\n')
