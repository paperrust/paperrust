// PR-408 (confirmation before a bulk assignment), PR-409 (password PDFs), PR-467 (shortcut help per page).
import { describe, expect, it, vi } from 'vitest'
import { bulkConfirmText, requestBulk } from './bulk-confirm'
import { classifyPdfError } from './pdf-password'
import { keysFor, KEYMAP } from './keys'

describe('bulk confirmation', () => {
  const change = { ids: [1, 2, 3], method: 'add_tag' as const, parameters: { tag: 5 }, done: 'ok' }
  it('names the change, the target value and the number of documents', () => {
    const c = bulkConfirmText('add_tag', 'Invoice', 3)
    expect(c.title).toBe('Confirm tag changes')
    expect(c.message).toBe('The tag "Invoice" will be added to 3 selected document(s).')
    expect(bulkConfirmText('set_correspondent', null, 2).message).toBe('The correspondent will be removed from 2 selected document(s).')
    expect(bulkConfirmText('set_storage_path', 'Tax', 4).message).toBe('The storage path "Tax" will be set on 4 selected document(s).')
    expect(bulkConfirmText('set_document_type', 'Letter', 1).title).toBe('Confirm document type change')
  })
  it('asking first makes no write call; cancelling (dropping the pending entry) therefore writes nothing', () => {
    const run = vi.fn()
    const pending = requestBulk(true, change, 'Invoice', run)
    expect(run).not.toHaveBeenCalled()
    expect(pending?.ids).toEqual([1, 2, 3])
    expect(pending?.message).toContain('3 selected')
  })
  it('with confirmations switched off in the settings the change runs directly', () => {
    const run = vi.fn()
    expect(requestBulk(false, change, 'Invoice', run)).toBeNull()
    expect(run).toHaveBeenCalledWith(change)
  })
})

describe('classifyPdfError', () => {
  it('asks for a password, reports a wrong one, and treats everything else as a failed preview', () => {
    expect(classifyPdfError({ name: 'PasswordException', code: 1 }, false)).toBe('password')
    expect(classifyPdfError({ name: 'PasswordException', code: 2 }, true)).toBe('wrong-password')
    expect(classifyPdfError({ name: 'PasswordException', code: 1 }, true)).toBe('wrong-password')
    expect(classifyPdfError({ name: 'InvalidPDFException' }, false)).toBe('failed')
    expect(classifyPdfError(null, false)).toBe('failed')
  })
})

describe('keysFor', () => {
  it('outside a document list the list commands are not offered', () => {
    const cmds = keysFor(false).map((k) => k.cmd)
    for (const c of ['next', 'prev', 'toggle-select', 'select-all', 'edit-title']) expect(cmds).not.toContain(c)
    for (const c of ['palette', 'help', 'go-inbox', 'theme', 'upload', 'escape']) expect(cmds).toContain(c)
  })
  it('in the workspace everything is shown', () => {
    expect(keysFor(true)).toEqual(KEYMAP)
  })
})
