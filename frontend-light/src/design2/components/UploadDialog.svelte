<!-- Upload window (button in the top bar, key u, command palette): drop files or choose them, they are sent at once.
     Drops are handled by DropZone, anywhere on the page. The rows below show the progress; after closing,
     the list at the bottom right (UploadTray) takes over. -->
<script lang="ts">
  import { t } from '../../lib/i18n'
  import { consumerStatus } from '../../stores/uploads.svelte'
  import { session } from '../../stores/settings.svelte'
  import { aiStatus } from '../ai/status.svelte'
  import { ui } from '../stores/ui.svelte'
  import Icon from './Icon.svelte'
  import SideSheet from './SideSheet.svelte'
  import UploadRows from './UploadRows.svelte'
  aiStatus.ensure()

  let input: HTMLInputElement | undefined = $state()
  const can = $derived(session.can('add', 'document'))
  const busy = $derived(consumerStatus.getConsumerStatusNotCompleted().length)
  const close = () => (ui.uploadOpen = false)
  function onchange(e: Event) {
    const el = e.target as HTMLInputElement
    const files = Array.from(el.files ?? [])
    el.value = ''
    if (files.length) consumerStatus.uploadFiles(files)
  }
</script>

<SideSheet title={t('common.upload_documents')} onclose={close} width="560px" center>
  {#if !can}
    <p class="d2-muted">{t('m.home.upload_no_permission')}</p>
  {:else}
    <div class="zone" class:over={ui.filesOver} id="d2-upload-zone">
      <Icon name="cloud-arrow-up" size="2.5rem" />
      {#if !ui.mobile}
        <p class="big">{ui.filesOver ? t('m.ui.drop_files_upload') : t('m.upload.drag_here')}</p>
        <p class="d2-muted">{t('m.upload.or')}</p>
      {/if}
      <button class="d2-btn primary" id="d2-upload-choose" onclick={() => input?.click()}>{t('m.home.choose_files')}</button>
      <input id="d2-upload-input" type="file" multiple class="d2-sr" tabindex="-1" aria-hidden="true" bind:this={input} {onchange} />
      {#if consumerStatus.folder}<p class="into"><Icon name="folder" />{t('m.folders.upload_into', { PH: consumerStatus.folder.name })}</p>{/if}
    </div>
    {#if aiStatus.vision}
      <label class="ai"><input type="checkbox" id="d2-upload-ai-ocr" bind:checked={consumerStatus.aiOcr} />{t('ui.use_ai_ocr')}</label>
      <p class="d2-muted hint">{t('ui.ai_ocr_upload_hint')} {t('ui.ai_ocr_hint')}</p>
    {/if}
    {#if consumerStatus.consumerStatus.length}
      <section class="list" aria-label={t('m.ui.uploads')} id="d2-upload-list">
        <h3 aria-live="polite">{busy ? t('m.ui.uploading_file_s', { PH: busy }) : t('m.ui.uploads_finished')}</h3>
        <UploadRows onopen={close} />
        {#if busy}<p class="d2-muted hint">{t('m.upload.close_hint')}</p>{/if}
      </section>
    {/if}
  {/if}
  {#snippet footer()}
    <button class="d2-btn" onclick={close}>{t('common.close')}</button>
  {/snippet}
</SideSheet>

<style>
  .zone {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--d2-s2);
    padding: var(--d2-s6) var(--d2-s4);
    border: 2px dashed var(--d2-border-strong);
    border-radius: var(--d2-r2);
    background: var(--d2-surface-2);
    color: var(--d2-text-2);
    text-align: center;
  }
  .zone.over {
    border-color: var(--d2-accent);
    background: var(--d2-accent-soft);
    color: var(--d2-accent-text);
  }
  p {
    margin: 0;
  }
  .big {
    font-size: var(--d2-fs-lg);
    font-weight: 600;
  }
  .into {
    display: inline-flex;
    align-items: center;
    gap: var(--d2-s1);
    margin-top: var(--d2-s2);
    overflow-wrap: anywhere;
  }
  .ai {
    display: flex;
    align-items: center;
    gap: var(--d2-s2);
    margin-top: var(--d2-s4);
    cursor: pointer;
  }
  .hint {
    margin-top: var(--d2-s1);
    font-size: var(--d2-fs-sm);
  }
  .list {
    margin-top: var(--d2-s5);
  }
  h3 {
    margin: 0 0 var(--d2-s3);
    font-size: var(--d2-fs-sm);
    font-weight: 600;
  }
  .list .hint {
    margin-top: var(--d2-s3);
  }
</style>
