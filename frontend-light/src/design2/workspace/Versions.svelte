<!-- Versions of a document, newest first: look at one (preview and text follow), download, name, delete, upload a new one. -->
<script lang="ts">
  import { onDestroy } from 'svelte'
  import { t } from '../../lib/i18n'
  import { api } from '../../api/client'
  import type { Document, DocumentVersionInfo } from '../../api/v1'
  import { session } from '../../stores/settings.svelte'
  import { toastService } from '../../stores/toasts.svelte'
  import { consumerStatus } from '../../stores/uploads.svelte'
  import { nextVersionLabel, taskIdFrom } from '../../components/document-detail/document-version-dropdown/versions'
  import Icon from '../components/Icon.svelte'
  import SideSheet from '../components/SideSheet.svelte'

  let {
    doc,
    selected,
    canEdit,
    onselect,
    onchange,
    onrefresh,
  }: {
    doc: Document
    /** version shown, null = the current one */
    selected: number | null
    canEdit: boolean
    onselect: (id: number | null) => void
    onchange: (versions: DocumentVersionInfo[]) => void
    /** the current version is another one now */
    onrefresh: () => Promise<void>
  } = $props()

  const versions = $derived(doc.versions ?? [])
  const shown = $derived(selected ?? versions[0]?.id)
  const nameOf = (v: DocumentVersionInfo) => v.version_label || t('m.workspace.version_n', { PH: versions.length - versions.indexOf(v) })
  const fmt = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' })

  let editing = $state<number | null>(null)
  let draft = $state('')
  async function saveLabel(v: DocumentVersionInfo) {
    if (editing !== v.id) return
    editing = null
    const next = nextVersionLabel(draft, v.version_label)
    if (next === undefined) return
    try {
      const r = await api.updateVersionLabel(doc.id, v.id, next)
      onchange(versions.map((x) => (x.id === v.id ? { ...x, version_label: r.version_label } : x)))
    } catch (e) {
      toastService.showError(t('detail.versions.label_error'), e)
    }
  }

  let deleting = $state<DocumentVersionInfo | null>(null)
  async function del() {
    const v = deleting
    deleting = null
    if (!v) return
    try {
      await api.deleteVersion(doc.id, v.id)
      if (shown === v.id) onselect(null)
      await onrefresh()
      toastService.showSuccess(t('m.workspace.version_deleted'))
    } catch (e) {
      toastService.showError(t('detail.versions.delete_error'), e)
    }
  }

  let label = $state('')
  let uploading = $state<'' | 'uploading' | 'processing'>('')
  let uploadError = $state('')
  let input = $state<HTMLInputElement>()
  let off: (() => void) | null = null
  onDestroy(() => off?.())
  /** The server works on the upload in the background and reports the end with the id of the task */
  function finished(task: string): Promise<string | null> {
    return new Promise((resolve) => {
      const end = (r: string | null) => {
        off?.()
        resolve(r)
      }
      const a = consumerStatus.onDocumentConsumptionFinished((s) => s.taskId === task && end(null))
      const b = consumerStatus.onDocumentConsumptionFailed((s) => s.taskId === task && end(s.message || t('detail.versions.upload_failed')))
      off = () => {
        a()
        b()
        off = null
      }
    })
  }
  async function upload(file: File) {
    uploadError = ''
    uploading = 'uploading'
    try {
      const task = taskIdFrom(await api.uploadVersion(doc.id, file, label.trim()))
      if (!task) throw new Error(t('detail.versions.missing_task_id'))
      uploading = 'processing'
      const failed = await finished(task)
      if (failed) uploadError = failed
      else {
        label = ''
        onselect(null)
        await onrefresh()
      }
    } catch (e: any) {
      uploadError = e?.message || t('detail.versions.upload_failed')
    } finally {
      uploading = ''
    }
  }
</script>

<div class="versions">
  {#if canEdit}
    <div class="up">
      {#if uploading}
        <p role="status"><span class="spin" aria-hidden="true"></span>{t(uploading === 'uploading' ? 'detail.versions.uploading' : 'detail.versions.processing')}</p>
      {:else}
        <label>
          <span class="d2-label">{t('m.workspace.version_label_new')}</span>
          <input class="d2-input" id="d2-version-label" bind:value={label} maxlength="64" placeholder={t('detail.optional')} autocomplete="off" />
        </label>
        <input type="file" class="d2-sr" id="d2-version-file" tabindex="-1" aria-label={t('detail.upload_new_version')} bind:this={input} onchange={(e) => { const f = e.currentTarget.files?.[0]; e.currentTarget.value = ''; if (f) void upload(f) }} />
        <button type="button" class="d2-btn sm" id="d2-version-upload" onclick={() => input?.click()}><Icon name="cloud-arrow-up" />{t('detail.upload_new_version')}</button>
      {/if}
      {#if uploadError}<p class="err" role="alert">{uploadError}</p>{/if}
    </div>
  {/if}
  <ol>
    {#each versions as v, i (v.id)}
      <li class:on={shown === v.id} data-version={v.id}>
        <div class="hd">
          {#if editing === v.id}
            <input class="d2-input" aria-label={t('detail.versions.version_label')} placeholder={t('detail.versions.version_label')} maxlength="64" bind:value={draft} {@attach (el: HTMLInputElement) => el.select()} onblur={() => saveLabel(v)}
              onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); void saveLabel(v) } else if (e.key === 'Escape') { e.stopPropagation(); editing = null } }} />
          {:else}
            <strong>{nameOf(v)}</strong>
            {#if i === 0}<span class="d2-chip">{t('m.workspace.version_current')}</span>{/if}
            {#if v.redacted}<span class="d2-chip">{t('m.workspace.version_redacted')}</span>{/if}
          {/if}
        </div>
        <div class="d2-muted meta">{v.added ? fmt.format(new Date(v.added)) : ''}{#if v.checksum}<span class="sum" title={v.checksum}>{v.checksum.slice(0, 8)}</span>{/if}</div>
        <div class="act">
          {#if versions.length > 1}
            <button type="button" class="d2-btn sm" class:on={shown === v.id} aria-pressed={shown === v.id} data-show onclick={() => onselect(i === 0 ? null : v.id)}><Icon name="eye" />{shown === v.id ? t('m.workspace.version_shown') : t('common.show')}</button>
          {/if}
          <a class="d2-btn ghost sm icon" href={api.downloadUrlFor(doc.id, false, v.id)} title="{t('common.download')}: {nameOf(v)}" aria-label="{t('common.download')}: {nameOf(v)}"><Icon name="download" /></a>
          {#if canEdit}
            <button type="button" class="d2-btn ghost sm icon" data-rename title="{t('m.workspace.version_rename')}: {nameOf(v)}" aria-label="{t('m.workspace.version_rename')}: {nameOf(v)}" onclick={() => { draft = v.version_label ?? ''; editing = v.id }}><Icon name="pencil" /></button>
            {#if !v.is_root && session.can('delete', 'document')}
              <button type="button" class="d2-btn ghost sm icon danger" data-delete title="{t('detail.delete_version')}: {nameOf(v)}" aria-label="{t('detail.delete_version')}: {nameOf(v)}" onclick={() => (deleting = v)}><Icon name="trash" /></button>
            {/if}
          {/if}
        </div>
      </li>
    {/each}
  </ol>
</div>

{#if deleting}
  <SideSheet title={t('detail.delete_version')} onclose={() => (deleting = null)} width="420px">
    <p><strong>{nameOf(deleting)}</strong></p>
    <p>{t('detail.versions.delete_confirm')} {t('common.operation_cannot_undone')}</p>
    {#snippet footer()}
      <button class="d2-btn" onclick={() => (deleting = null)}>{t('common.cancel')}</button>
      <button class="d2-btn danger primary" id="d2-version-delete-confirm" onclick={del}><Icon name="trash" />{t('common.delete')}</button>
    {/snippet}
  </SideSheet>
{/if}

<style>
  .versions {
    padding: var(--d2-s4);
  }
  .up {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--d2-s2);
    margin-bottom: var(--d2-s4);
    padding-bottom: var(--d2-s4);
    border-bottom: 1px solid var(--d2-border);
  }
  .up label {
    width: 100%;
  }
  .up p {
    display: flex;
    align-items: center;
    gap: var(--d2-s2);
    font-size: var(--d2-fs-sm);
  }
  .err {
    color: var(--d2-danger);
  }
  .spin {
    width: 12px;
    height: 12px;
    border: 2px solid var(--d2-border-strong);
    border-top-color: var(--d2-accent);
    border-radius: 50%;
    animation: turn 0.8s linear infinite;
  }
  @keyframes turn {
    to {
      transform: rotate(360deg);
    }
  }
  ol {
    display: flex;
    flex-direction: column;
    gap: var(--d2-s2);
    margin: 0;
    padding: 0;
    list-style: none;
  }
  li {
    padding: var(--d2-s2) var(--d2-s3);
    border: 1px solid var(--d2-border);
    border-radius: var(--d2-r2);
  }
  li.on {
    border-color: var(--d2-accent);
  }
  .hd {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--d2-s2);
    overflow-wrap: anywhere;
  }
  .meta {
    display: flex;
    justify-content: space-between;
    font-size: var(--d2-fs-xs);
  }
  .sum {
    font-family: var(--d2-mono);
  }
  .act {
    display: flex;
    align-items: center;
    gap: 2px;
    margin-top: var(--d2-s1);
  }
  .act .d2-btn:first-child:not(.icon) {
    margin-right: auto;
  }
</style>
