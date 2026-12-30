<!-- Save the current list (filter, sorting, table columns) as a view, or update the view it comes from. -->
<script lang="ts">
  import { untrack } from 'svelte'
  import { t } from '../../lib/i18n'
  import { api } from '../../api/client'
  import { data } from '../../stores/data.svelte'
  import type { SavedView } from '../../api/v1'
  import { router } from '../../router.svelte'
  import { session, rawValue, SETTINGS_KEYS } from '../../stores/settings.svelte'
  import { setSetting, storeSettings } from '../../stores/settingsSave.svelte'
  import { toastService } from '../../stores/toasts.svelte'
  import { generateFilterName, visibilityAfterCreate } from '../../components/document-list/save-view-config-dialog/save-view'
  import { VIEWS_VISIBLE_KEY } from '../home/widgets'
  import { listMode } from '../stores/listmode.svelte'
  import { ws } from '../stores/workspace.svelte'
  import SideSheet from '../components/SideSheet.svelte'

  let { onclose }: { onclose: () => void } = $props()

  const origin = untrack(() => data.savedViews.find((v) => v.id === ws.viewId))
  const canUpdate = !!origin && session.can('change', 'savedview') && session.hasObjectPermissions('change', origin)
  const canAdd = session.can('add', 'savedview')
  let update = $state(canUpdate)
  let name = $state(
    untrack(() =>
      generateFilterName(
        ws.rulesToSave(),
        { correspondent: (id) => data.correspondents.get(id), documentType: (id) => data.documentTypes.get(id), storagePath: (id) => data.storagePaths.get(id), tag: (id) => data.tags.get(id) },
        t,
      ),
    ),
  )
  let inSidebar = $state(true)
  let onHome = $state(false)
  let busy = $state(false)
  let error = $state('')

  function describe(e: any): string {
    const b = e?.body
    if (!b || typeof b !== 'object') return e?.message ?? String(e)
    return Object.values(b).flat().map((v: any) => (typeof v === 'object' ? (v?.value ?? JSON.stringify(v)) : String(v))).join(' ')
  }
  const ids = (key: string) => {
    const v = rawValue(session.settings, key)
    const known = new Set(data.savedViews.map((x) => x.id))
    return Array.isArray(v) ? (v as number[]).filter((id) => known.has(id)) : []
  }

  async function save() {
    if (busy || (!update && !name.trim())) return
    busy = true
    error = ''
    const table = listMode.mode === 'table'
    const old = origin as (SavedView & { display_mode?: string | null }) | undefined
    const body: Record<string, unknown> = {
      filter_rules: ws.rulesToSave(),
      sort_field: ws.state.sortField,
      sort_reverse: ws.state.sortReverse,
      // the list of this design has no setting of its own in a view: keep the cards the classic interface shows
      display_mode: table ? 'table' : update && old?.display_mode && old.display_mode !== 'table' ? old.display_mode : 'smallCards',
      ...(table ? { display_fields: listMode.columns } : {}),
    }
    try {
      const v = update && origin ? await api.patchSavedView({ id: origin.id, ...body }) : await api.createSavedView({ name: name.trim(), ...body })
      if (!update) {
        const next = visibilityAfterCreate(ids(VIEWS_VISIBLE_KEY), ids(SETTINGS_KEYS.SIDEBAR_VIEWS_VISIBLE_IDS), v.id, onHome, inSidebar)
        setSetting(VIEWS_VISIBLE_KEY, next.dashboard)
        setSetting(SETTINGS_KEYS.SIDEBAR_VIEWS_VISIBLE_IDS, next.sidebar)
        await storeSettings().catch((e) => toastService.showError(t('list.view_created_visibility_error', { PH: v.name }), e))
      }
      data.savedViews = update ? data.savedViews.map((x) => (x.id === v.id ? v : x)) : [...data.savedViews, v]
      listMode.forget(v.id)
      data.refreshViewCounts()
      toastService.showSuccess(t(update ? 'list.view_saved' : 'list.view_created', { PH: v.name }))
      onclose()
      router.navigate(`view/${v.id}`)
    } catch (e) {
      error = describe(e)
      busy = false
    }
  }
</script>

<SideSheet title={t('dialog.save_view.title')} {onclose} width="420px">
  <form id="d2-save-view" onsubmit={(e) => { e.preventDefault(); void save() }}>
    {#if canUpdate && canAdd}
      <div role="radiogroup" aria-label={t('dialog.save_view.title')}>
        <label class="d2-check"><input type="radio" name="d2-save-how" id="d2-save-update" checked={update} onchange={() => (update = true)} />{t('m.workspace.view_update', { PH: origin?.name ?? '' })}</label>
        <label class="d2-check"><input type="radio" name="d2-save-how" id="d2-save-new" checked={!update} onchange={() => (update = false)} />{t('m.workspace.view_save_new')}</label>
      </div>
    {:else if canUpdate}
      <p>{t('m.workspace.view_update', { PH: origin?.name ?? '' })}</p>
    {/if}
    {#if !update}
      <label>
        <span class="d2-label">{t('common.name')}</span>
        <!-- svelte-ignore a11y_autofocus -->
        <input class="d2-input" id="d2-save-name" bind:value={name} required maxlength="128" autocomplete="off" autofocus />
      </label>
      <label class="d2-check"><input type="checkbox" id="d2-save-sidebar" bind:checked={inSidebar} />{t('manage.views.show_in_sidebar')}</label>
      <label class="d2-check"><input type="checkbox" id="d2-save-home" bind:checked={onHome} />{t('manage.views.show_dashboard')}</label>
    {/if}
    <p class="d2-muted">{listMode.mode === 'table' ? t('m.workspace.view_save_hint_table') : t('m.workspace.view_save_hint')}</p>
    {#if error}<p class="err" role="alert">{error}</p>{/if}
  </form>
  {#snippet footer()}
    <button type="button" class="d2-btn" onclick={onclose}>{t('common.cancel')}</button>
    <button type="submit" form="d2-save-view" class="d2-btn primary" id="d2-save-submit" disabled={busy || (!update && !name.trim())}>{t('common.save')}</button>
  {/snippet}
</SideSheet>

<style>
  form,
  [role='radiogroup'] {
    display: flex;
    flex-direction: column;
    gap: var(--d2-s3);
  }
  .err {
    color: var(--d2-danger);
  }
</style>
