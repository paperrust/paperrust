// List or table in the workspace, and the columns of the table. The choice belongs to the user (ui_settings); a saved view
// brings its own (display_mode, display_fields), changes there last until the page is reloaded or the view is saved.
import { data } from '../../stores/data.svelte'
import { session, SETTINGS_KEYS } from '../../stores/settings.svelte'
import { cleanColumns } from '../lib/list-columns'
import { ws } from './workspace.svelte'

export type ListMode = 'list' | 'table'
const MODE_KEY = 'paperrust:list_mode'
const NOTES_KEY = 'paperrust:search_notes'
const COLUMNS_KEY = 'paperrust:table_columns'
type ViewDisplay = { display_mode?: string | null; display_fields?: string[] | null }

class ListModeState {
  private changed = $state<Record<number, { mode?: ListMode; columns?: string[] }>>({})

  private get view() {
    const id = ws.viewId
    return id === null ? undefined : (data.savedViews.find((v) => v.id === id) as (ViewDisplay & { id: number }) | undefined)
  }
  private get own() {
    return session.settings?.paperrust as { list_mode?: string; table_columns?: unknown; search_notes?: boolean } | undefined
  }

  get mode(): ListMode {
    const v = this.view
    if (v && this.changed[v.id]?.mode) return this.changed[v.id].mode!
    return (v?.display_mode ? v.display_mode : this.own?.list_mode) === 'table' ? 'table' : 'list'
  }

  get columns(): string[] {
    const v = this.view
    const cols = (v && (this.changed[v.id]?.columns ?? v.display_fields)) || this.own?.table_columns
    return cleanColumns(cols, data.customFields.map((f) => f.id))
  }

  /** New searches also look into the notes (a list with a search keeps its own way) */
  get searchNotes(): boolean {
    return !!this.own?.search_notes && !!session.get(SETTINGS_KEYS.NOTES_ENABLED) && session.can('view', 'note')
  }
  setSearchNotes(on: boolean) {
    this.store(NOTES_KEY, on)
  }

  /** The open saved view is shown differently from how it is stored */
  get dirty(): boolean {
    const v = this.view
    return !!v && !!this.changed[v.id]
  }

  setMode(mode: ListMode) {
    this.change({ mode }, MODE_KEY, mode)
  }

  setColumns(columns: string[]) {
    this.change({ columns }, COLUMNS_KEY, columns)
  }

  /** after saving the view */
  forget(viewId: number) {
    delete this.changed[viewId]
  }

  private change(c: { mode?: ListMode; columns?: string[] }, key: string, value: unknown) {
    const v = this.view
    if (v) this.changed[v.id] = { ...this.changed[v.id], ...c }
    else this.store(key, value)
  }

  private store(key: string, value: unknown) {
    void import('../../stores/settingsSave.svelte').then((m) => (m.setSetting(key, value), m.storeSettings())).catch(() => {})
  }
}

export const listMode = new ListModeState()
