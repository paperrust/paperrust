// Confirmation before a bulk assignment in the workspace (docs/FRONTEND-PARITY.md B1): which change, which target
// value, how many documents. Same texts and the same user setting as the classic bulk editor.
import { t } from '../../lib/i18n'

export type AssignMethod = 'add_tag' | 'remove_tag' | 'set_correspondent' | 'set_document_type' | 'set_storage_path'

export interface BulkConfirm {
  title: string
  message: string
}

/** `name` = target value, null = "remove the assignment" (not possible for tags) */
export function bulkConfirmText(method: AssignMethod, name: string | null, count: number): BulkConfirm {
  switch (method) {
    case 'add_tag':
      return { title: t('bulk.confirm_tags'), message: t('bulk.tags_add_one', { PH: name ?? '', PH_1: count }) }
    case 'remove_tag':
      return { title: t('bulk.confirm_tags'), message: t('bulk.tags_remove_one', { PH: name ?? '', PH_1: count }) }
    case 'set_correspondent':
      return { title: t('bulk.confirm_correspondent'), message: name === null ? t('bulk.correspondent_remove', { PH: count }) : t('bulk.correspondent_set', { PH: name, PH_1: count }) }
    case 'set_document_type':
      return { title: t('bulk.confirm_document_type'), message: name === null ? t('bulk.document_type_remove', { PH: count }) : t('bulk.document_type_set', { PH: name, PH_1: count }) }
    case 'set_storage_path':
      return { title: t('bulk.confirm_storage_path'), message: name === null ? t('bulk.storage_path_remove', { PH: count }) : t('bulk.storage_path_set', { PH: name, PH_1: count }) }
  }
}

/**
 * A change waiting for the user's decision. The ids are fixed when the question is asked, so the write call
 * covers exactly the documents the confirmation names – or nothing at all on cancel.
 */
export interface PendingBulk<P = Record<string, unknown>> extends BulkConfirm {
  ids: number[]
  method: AssignMethod
  parameters: P
  done: string
}

/** Decide what to do with a requested change: ask first (returns the pending entry) or run right away (null). */
export function requestBulk<P>(askFirst: boolean, change: Omit<PendingBulk<P>, 'title' | 'message'>, name: string | null, run: (p: Omit<PendingBulk<P>, 'title' | 'message'>) => void): PendingBulk<P> | null {
  if (!askFirst) {
    run(change)
    return null
  }
  return { ...change, ...bulkConfirmText(change.method, name, change.ids.length) }
}
