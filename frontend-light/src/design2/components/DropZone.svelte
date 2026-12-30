<!-- Drop files anywhere → upload (shared upload store, progress via XHR + /ws/status/). In the folder view the files
     go into the open folder (consumerStatus.folder, set by the workspace).
     While the upload window is open, its drop area lights up instead of the overlay. -->
<script lang="ts">
  import { t } from '../../lib/i18n'
  import { consumerStatus } from '../../stores/uploads.svelte'
  import { session } from '../../stores/settings.svelte'
  import { aiStatus } from '../ai/status.svelte'
  import { ui } from '../stores/ui.svelte'
  import Icon from './Icon.svelte'

  let depth = $state(0)
  $effect(() => {
    ui.filesOver = depth > 0
  })
  const hasFiles = (e: DragEvent) => !!e.dataTransfer && [...e.dataTransfer.types].includes('Files')
  const can = () => session.can('add', 'document')
</script>

<svelte:window
  ondragenter={(e) => {
    if (!hasFiles(e) || !can()) return
    e.preventDefault()
    depth++
  }}
  ondragover={(e) => {
    if (hasFiles(e) && can()) e.preventDefault()
  }}
  ondragleave={(e) => {
    if (!hasFiles(e)) return
    depth = Math.max(0, depth - 1)
  }}
  ondrop={(e) => {
    if (!hasFiles(e) || !can()) return
    e.preventDefault()
    depth = 0
    const files = Array.from(e.dataTransfer?.files ?? [])
    if (files.length) consumerStatus.uploadFiles(files)
  }}
/>

{#if depth > 0 && !ui.uploadOpen}
  <div class="drop" aria-hidden="true">
    <div class="box"><Icon name="cloud-arrow-up" size="2.5rem" /><p>{t('m.ui.drop_files_upload')}</p>
      {#if consumerStatus.folder}<p class="into">{t('m.folders.upload_into', { PH: consumerStatus.folder.name })}</p>{/if}
      {#if aiStatus.vision && consumerStatus.aiOcr}<p class="into">{t('ui.use_ai_ocr')}</p>{/if}</div>
  </div>
{/if}

<style>
  .drop {
    position: fixed;
    inset: 0;
    z-index: 90;
    display: flex;
    align-items: center;
    justify-content: center;
    background: color-mix(in srgb, var(--d2-accent) 14%, var(--d2-overlay));
    pointer-events: none;
  }
  .box {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--d2-s3);
    padding: var(--d2-s6) 64px;
    border: 2px dashed var(--d2-accent);
    border-radius: 16px;
    background: var(--d2-surface);
    color: var(--d2-accent-text);
    font-size: var(--d2-fs-xl);
    font-weight: 600;
  }
  .box p {
    margin: 0;
  }
  .into {
    color: var(--d2-text-2);
    font-size: var(--d2-fs-md, 1rem);
    font-weight: 500;
  }
</style>
