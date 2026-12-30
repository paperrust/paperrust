<!-- Recognized text of the document (or of the version shown); can be corrected. Saved on purpose with a button, not by
     itself like the fields: the search and the suggestions work with this text. An unsaved text stays with the tab. -->
<script lang="ts">
  import { tick, untrack } from 'svelte'
  import { t } from '../../lib/i18n'
  import { api } from '../../api/client'
  import type { Document } from '../../api/v1'
  import { toastService } from '../../stores/toasts.svelte'
  import { docTabs } from '../stores/doctabs.svelte'
  import Icon from '../components/Icon.svelte'

  let { doc, version = null, canEdit, onsaved }: { doc: Document; version?: number | null; canEdit: boolean; onsaved: (content: string) => void } = $props()
  const view = untrack(() => docTabs.view(doc.id))
  const key = $derived(version ?? 0)
  let draft = $state<string | null>(untrack(() => view.drafts?.[version ?? 0] ?? null))
  let busy = $state(false)
  let el = $state<HTMLTextAreaElement>()
  function set(v: string | null) {
    draft = v
    const { [key]: _, ...rest } = view.drafts ?? {}
    view.drafts = v === null ? rest : { ...rest, [key]: v }
  }
  async function edit() {
    set(doc.content ?? '')
    await tick()
    el?.focus()
    el?.setSelectionRange(0, 0)
  }
  async function save() {
    if (draft === null) return
    busy = true
    try {
      await api.patchDocument({ id: doc.id, content: draft }, version)
      onsaved(draft)
      set(null)
      toastService.showSuccess(t('m.workspace.text_saved'))
    } catch (e) {
      toastService.showError(t('detail.error_saving_document'), e)
    } finally {
      busy = false
    }
  }
</script>

<div class="box">
  {#if draft !== null}
    <textarea class="d2-textarea" id="d2-content-text" bind:this={el} value={draft} oninput={(e) => set(e.currentTarget.value)} aria-label={t('common.content')} disabled={busy}></textarea>
    <div class="bar">
      <button type="button" class="d2-btn sm" id="d2-content-cancel" disabled={busy} onclick={() => set(null)}>{t('common.cancel')}</button>
      <button type="button" class="d2-btn primary sm" id="d2-content-save" disabled={busy || draft === (doc.content ?? '')} onclick={save}>{t('common.save')}</button>
    </div>
  {:else}
    {#if canEdit}
      <div class="bar top"><button type="button" class="d2-btn sm" id="d2-content-edit" onclick={edit}><Icon name="pencil" />{t('m.workspace.text_edit')}</button></div>
    {/if}
    <pre data-find={doc.content ? '' : undefined}>{doc.content || t('m.workspace.no_text_content')}</pre>
  {/if}
</div>

<style>
  .box {
    display: flex;
    flex-direction: column;
    min-height: 100%;
    padding: var(--d2-s3) var(--d2-s4);
  }
  .box:has(textarea) {
    height: 100%;
  }
  textarea {
    flex: 1;
    min-height: 160px;
    resize: none;
    font-size: var(--d2-fs-sm);
    line-height: 1.5;
  }
  .bar {
    display: flex;
    flex: none;
    justify-content: flex-end;
    gap: var(--d2-s2);
    padding-top: var(--d2-s3);
  }
  .bar.top {
    padding: 0 0 var(--d2-s2);
  }
  pre {
    margin: 0;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    font-family: var(--d2-font);
    font-size: var(--d2-fs-sm);
  }
</style>
