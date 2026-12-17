// Port of services/open-documents.service.ts: open documents (max. 5) in sessionStorage under the
// same key as Angular, "unsaved" marker, closing with confirmation (confirmation dialog).
import type { Document } from '../api/v1'
import { api } from '../api/client'
import { t } from '../lib/i18n'
import { modals } from '../lib/modal.svelte'
import ConfirmDialog from '../components/common/confirm-dialog/ConfirmDialog.svelte'
import { toastService } from './toasts.svelte'
import { claimOpenDocuments, OPEN_DOCUMENTS_KEY } from './account-storage'

export { OPEN_DOCUMENTS_KEY }
const MAX_OPEN_DOCUMENTS = 5

export class OpenDocumentsState {
  version = $state(0)
  private openDocuments: Document[] = []
  private dirtyDocuments = new Set<number>()

  /** Signed-in user the entries belong to; nothing is read from or written to the storage before bind(). */
  private userId: number | null = null

  constructor(private storage: Storage | null = typeof sessionStorage !== 'undefined' ? sessionStorage : null) {}

  /**
   * Called once the current user is known (main.ts, before the UI is mounted). Entries stored by another account
   * in this tab are dropped unread: they hold titles, notes and field values that account was allowed to see.
   */
  bind(userId: number | null | undefined) {
    this.userId = userId ?? null
    this.openDocuments = []
    this.dirtyDocuments.clear()
    if (claimOpenDocuments(userId, this.storage)) {
      this.load()
      this.verify()
    }
    this.version++
  }

  /**
   * Restored entries were stored earlier in this tab: ask the server whether each document may still be read.
   * A revoked or deleted one is dropped (title and cached fields included); other errors change nothing.
   */
  private verify() {
    for (const { id } of [...this.openDocuments]) {
      api.getDocument(id, null, 'id').then(
        () => {},
        (e) => {
          const status = (e as { status?: number } | null)?.status
          if (status !== 403 && status !== 404) return
          const index = this.openDocuments.findIndex((d) => d.id == id)
          if (index < 0) return
          this.openDocuments.splice(index, 1)
          this.dirtyDocuments.delete(id)
          this.save()
        },
      )
    }
  }

  load() {
    const raw = this.storage?.getItem(OPEN_DOCUMENTS_KEY)
    if (!raw) return
    try {
      const v = JSON.parse(raw)
      this.openDocuments = Array.isArray(v) ? v.filter((d) => d && typeof d === 'object' && typeof d.id === 'number') : []
    } catch {
      this.storage?.removeItem(OPEN_DOCUMENTS_KEY)
      this.openDocuments = []
    }
  }

  get documents(): Document[] {
    this.version
    return this.openDocuments
  }

  getOpenDocument(id: number): Document | undefined {
    this.version
    return this.openDocuments.find((d) => d.id == id)
  }

  /** Open; with 5 open, the oldest is closed (with confirmation). */
  async openDocument(doc: Document): Promise<boolean> {
    if (this.openDocuments.find((d) => d.id == doc.id)) return true
    if (this.openDocuments.length == MAX_OPEN_DOCUMENTS) {
      const closed = await this.closeDocument(this.openDocuments[MAX_OPEN_DOCUMENTS - 1])
      if (closed) this.finishOpen(doc)
      return closed
    }
    this.finishOpen(doc)
    return true
  }

  private finishOpen(doc: Document) {
    this.openDocuments.unshift(doc)
    this.dirtyDocuments.delete(doc.id)
    this.save()
  }

  setDirty(doc: Document, dirty: boolean, changedFields: object = {}) {
    const existing = this.openDocuments.find((d) => d.id == doc.id)
    if (!existing) return
    if (dirty) {
      this.dirtyDocuments.add(doc.id)
      existing.__changedFields = Object.keys(changedFields).filter((k) => k !== 'id')
    } else {
      this.dirtyDocuments.delete(doc.id)
      existing.__changedFields = []
    }
    this.save()
  }

  hasDirty() {
    this.version
    return this.dirtyDocuments.size > 0
  }

  isDirty(doc: { id: number } | undefined | null) {
    this.version
    return !!doc && this.dirtyDocuments.has(doc.id)
  }

  /** Take over server state, keep unsaved fields */
  refreshDocument(id: number) {
    if (!this.openDocuments.some((d) => d.id == id)) return
    api.getDocument(id).then(
      (doc) => {
        const open = this.openDocuments.find((d) => d.id == id)
        if (!open) return
        const unsaved = Object.fromEntries((open.__changedFields ?? []).map((f) => [f, (open as any)[f]]))
        Object.assign(open, doc, unsaved)
        this.save()
      },
      (e) => {
        // The list may have changed while the request ran: look the entry up again by id, never by position.
        const index = this.openDocuments.findIndex((d) => d.id == id)
        if (index < 0) return
        const status = (e as { status?: number } | null)?.status
        if (status === 404 || status === 403) {
          // gone or no longer permitted: the entry (and its cached content) must not stay
          this.openDocuments.splice(index, 1)
          this.dirtyDocuments.delete(id)
          this.save()
          return
        }
        // transient failure: keep the entry and its unsaved changes, tell the user the refresh failed
        toastService.showError(t('common.error_while_loading_documents'), e)
      },
    )
  }

  async closeDocument(doc: Document): Promise<boolean> {
    const index = this.openDocuments.findIndex((d) => d.id == doc.id)
    if (index == -1) return true
    if (!this.dirtyDocuments.has(doc.id)) {
      this.openDocuments.splice(index, 1)
      this.save()
      return true
    }
    const ref = modals.open<string>(
      ConfirmDialog,
      {
        title: t('common.unsaved_changes'),
        messageBold: t('app.unsaved_changes_document') + ' "' + doc.title + '".',
        message: t('app.sure_want_close_document'),
        btnClass: 'btn-warning',
        btnCaption: t('app.close_document'),
      },
      { backdrop: 'static' },
    )
    const r = await ref.result
    if (r !== 'confirm') return false
    const i = this.openDocuments.findIndex((d) => d.id == doc.id)
    if (i > -1) this.openDocuments.splice(i, 1)
    this.dirtyDocuments.delete(doc.id)
    this.save()
    return true
  }

  async closeAll(): Promise<boolean> {
    if (this.dirtyDocuments.size) {
      const ref = modals.open<string>(
        ConfirmDialog,
        {
          title: t('common.unsaved_changes'),
          messageBold: t('app.unsaved_changes'),
          message: t('app.sure_want_close_all'),
          btnClass: 'btn-warning',
          btnCaption: t('app.close_documents'),
        },
        { backdrop: 'static' },
      )
      if ((await ref.result) !== 'confirm') return false
    }
    this.openDocuments.splice(0, this.openDocuments.length)
    this.dirtyDocuments.clear()
    this.save()
    return true
  }

  save() {
    this.version++
    if (this.userId === null) return
    try {
      // The extracted text is always taken from the server again when a document is shown (DocumentDetail); it is
      // only kept in the tab storage while it carries an unsaved edit.
      const slim = this.openDocuments.map((d) => (d.__changedFields?.includes('content') ? d : { ...d, content: undefined }))
      this.storage?.setItem(OPEN_DOCUMENTS_KEY, JSON.stringify(slim))
    } catch (e) {
      console.error('Error saving open documents to session storage', e)
    }
  }
}

export const openDocuments = new OpenDocumentsState()
