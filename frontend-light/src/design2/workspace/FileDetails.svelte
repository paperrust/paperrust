<!-- File details of a document (or of one of its versions): stored name, sizes, checksums and the metadata inside the file.
     Asked for when the section is opened. -->
<script lang="ts">
  import { t } from '../../lib/i18n'
  import { api } from '../../api/client'
  import type { DocumentMetadata, MetadataEntry } from '../../api/v1'
  import { toastService } from '../../stores/toasts.svelte'
  import { fileSize } from '../../components/common/system-status-dialog/system-status'
  import Icon from '../components/Icon.svelte'

  let { id, version = null }: { id: number; version?: number | null } = $props()
  let open = $state(false)
  let meta = $state<DocumentMetadata | null>(null)
  let error = $state('')
  $effect(() => {
    if (!open) return
    const [i, v] = [id, version]
    meta = null
    error = ''
    api
      .getMetadata(i, v)
      .then((m) => i === id && v === version && (meta = m))
      .catch((e) => (error = `${t('detail.error_retrieving_metadata')} (${e?.message ?? e})`))
  })
  const rows = $derived<[string, string | null | undefined, boolean?][]>(
    meta
      ? [
          [t('detail.media_filename'), meta.media_filename],
          [t('detail.original_file_size'), meta.original_size == null ? null : fileSize(meta.original_size)],
          [t('detail.original_mime_type'), meta.original_mime_type],
          [t('detail.original_sha256_checksum'), meta.original_checksum, true],
          [t('detail.archive_file_size'), meta.has_archive_version && meta.archive_size != null ? fileSize(meta.archive_size) : null],
          [t('detail.archive_sha256_checksum'), meta.has_archive_version ? meta.archive_checksum : null, true],
        ]
      : [],
  )
  const inside = $derived<[string, MetadataEntry[]][]>([
    [t('detail.original_document_metadata'), meta?.original_metadata ?? []],
    [t('detail.archived_document_metadata'), meta?.archive_metadata ?? []],
  ])
  async function copy(v: string) {
    try {
      await navigator.clipboard.writeText(v)
      toastService.showInfo(t('m.workspace.copied'))
    } catch (e) {
      toastService.showError(t('m.workspace.copy_failed'), e)
    }
  }
</script>

<details bind:open id="d2-file-details">
  <summary>{t('m.workspace.file_details')}</summary>
  {#if error}
    <p class="err" role="alert">{error}</p>
  {:else if !meta}
    <p class="d2-muted" aria-busy="true">{t('common.loading')}</p>
  {:else}
    <dl>
      {#each rows as [k, v, sum] (k)}
        {#if v}
          <dt>{k}</dt>
          <dd class:sum>{v}{#if sum}<button type="button" class="d2-btn ghost sm icon" title={t('common.copy')} aria-label="{t('common.copy')}: {k}" onclick={() => copy(v)}><Icon name="copy" /></button>{/if}</dd>
        {/if}
      {/each}
    </dl>
    {#each inside as [title, list] (title)}
      {#if list.length}
        <h4>{title}</h4>
        <dl>{#each list as m, i (i)}<dt>{m.prefix ? `${m.prefix}:` : ''}{m.key}</dt><dd>{m.value}</dd>{/each}</dl>
      {/if}
    {/each}
  {/if}
</details>

<style>
  details {
    margin: 0 var(--d2-s4) var(--d2-s4);
    font-size: var(--d2-fs-sm);
  }
  summary {
    padding: var(--d2-s1) 0;
    color: var(--d2-text-2);
    font-weight: 600;
    cursor: pointer;
  }
  dl {
    display: flex;
    flex-direction: column;
    margin: var(--d2-s2) 0;
  }
  dt {
    color: var(--d2-text-2);
    font-size: var(--d2-fs-xs);
  }
  dd {
    margin: 0 0 var(--d2-s2);
    overflow-wrap: anywhere;
  }
  .sum {
    display: flex;
    align-items: center;
    gap: 4px;
    font-family: var(--d2-mono);
    font-size: var(--d2-fs-xs);
  }
  h4 {
    font-size: var(--d2-fs-sm);
  }
  .err {
    color: var(--d2-danger);
  }
</style>
