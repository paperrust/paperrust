<!-- Rows of the upload list: progress per file (upload 0–20 %, processing 20–100 %), result with link.
     Used by the list at the bottom right (UploadTray) and by the upload window (UploadDialog). -->
<script lang="ts">
  import { t } from '../../lib/i18n'
  import { router } from '../../router.svelte'
  import { consumerStatus, FileStatusPhase, FILE_STATUS_MESSAGES } from '../../stores/uploads.svelte'
  import Icon from './Icon.svelte'

  /** onopen: a finished document is opened from the list */
  let { onopen = undefined }: { onopen?: () => void } = $props()
  const list = $derived(consumerStatus.consumerStatus)
  const msgOf = (m: string) => (FILE_STATUS_MESSAGES[m] ? t(FILE_STATUS_MESSAGES[m]) : m)
</script>

<ul>
  {#each list as s, i (i)}
    <li class:fail={s.phase === FileStatusPhase.FAILED} class:ok={s.phase === FileStatusPhase.SUCCESS}>
      <div class="line">
        <Icon name={s.phase === FileStatusPhase.FAILED ? 'exclamation-triangle' : s.phase === FileStatusPhase.SUCCESS ? 'check-circle' : 'file-earmark-arrow-up'} />
        <span class="fn" title={s.filename}>{s.filename}</span>
        {#if s.phase === FileStatusPhase.SUCCESS && s.documentId}
          <a class="d2-btn sm" href={router.href('documents/' + s.documentId)} onclick={() => onopen?.()}>{t('common.open')}</a>
        {/if}
        {#if s.phase >= FileStatusPhase.SUCCESS}
          <button class="d2-btn ghost sm icon" aria-label={t('common.dismiss')} title={t('common.dismiss')} onclick={() => consumerStatus.dismiss(s)}><Icon name="x-lg" /></button>
        {/if}
      </div>
      <div class="bar" role="progressbar" aria-label={s.filename} aria-valuemin="0" aria-valuemax="100" aria-valuenow={Math.round(s.getProgress() * 100)}>
        <span style:width={`${Math.round(s.getProgress() * 100)}%`}></span>
      </div>
      <p class="msg">{msgOf(s.message) || (s.phase === FileStatusPhase.UPLOADING ? t('common.uploading') : '')}</p>
    </li>
  {/each}
</ul>

<style>
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  li + li {
    margin-top: var(--d2-s3);
  }
  .line {
    display: flex;
    align-items: center;
    gap: var(--d2-s2);
    font-size: var(--d2-fs-sm);
  }
  .fn {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .bar {
    height: 4px;
    margin-top: 6px;
    border-radius: 2px;
    background: var(--d2-surface-3);
    overflow: hidden;
  }
  .bar span {
    display: block;
    height: 100%;
    background: var(--d2-accent);
    transition: width 0.2s;
  }
  .ok .bar span {
    background: var(--d2-ok);
  }
  .fail .bar span {
    background: var(--d2-danger);
  }
  .msg {
    margin-top: 2px;
    color: var(--d2-text-3);
    font-size: var(--d2-fs-xs);
  }
  .fail .msg {
    color: var(--d2-danger);
  }
</style>
