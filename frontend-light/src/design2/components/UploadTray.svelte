<!-- Upload list, bottom right in the stack of App.svelte: hidden while the upload window shows the same rows. -->
<script lang="ts">
  import { t } from '../../lib/i18n'
  import { consumerStatus } from '../../stores/uploads.svelte'
  import Icon from './Icon.svelte'
  import UploadRows from './UploadRows.svelte'

  let collapsed = $state(false)
  const open = $derived(consumerStatus.getConsumerStatusNotCompleted().length)
</script>

<section class="tray" aria-label={t('m.ui.uploads')} id="d2-upload-tray">
  <div class="head">
    <strong>{open ? t('m.ui.uploading_file_s', { PH: open }) : t('m.ui.uploads_finished')}</strong>
    <button class="d2-btn ghost sm icon" aria-label={collapsed ? t('m.ui.expand') : t('m.ui.collapse')} title={collapsed ? t('m.ui.expand') : t('m.ui.collapse')} aria-expanded={!collapsed} onclick={() => (collapsed = !collapsed)}><Icon name={collapsed ? 'chevron-left' : 'chevron-down'} /></button>
    {#if !open}<button class="d2-btn ghost sm icon" aria-label={t('common.dismiss_all')} title={t('common.dismiss_all')} onclick={() => consumerStatus.dismissCompleted()}><Icon name="x-lg" /></button>{/if}
  </div>
  {#if !collapsed}
    <div class="rows d2-scroll"><UploadRows /></div>
  {/if}
</section>

<style>
  .tray {
    flex: 0 1 auto;
    min-height: 0;
    max-height: 50vh;
    pointer-events: auto;
    display: flex;
    flex-direction: column;
    border: 1px solid var(--d2-border);
    border-radius: var(--d2-r2);
    background: var(--d2-surface);
    box-shadow: var(--d2-shadow-2);
  }
  .head {
    display: flex;
    align-items: center;
    gap: var(--d2-s1);
    padding: var(--d2-s2) var(--d2-s2) var(--d2-s2) var(--d2-s3);
    border-bottom: 1px solid var(--d2-border);
  }
  .head strong {
    flex: 1;
    font-size: var(--d2-fs-sm);
  }
  .rows {
    padding: var(--d2-s2) var(--d2-s3);
  }
</style>
