<!-- Why a document is in the search results: the matching passage of its text, and of its notes. -->
<script lang="ts">
  import { t } from '../../lib/i18n'
  import type { Document } from '../../api/v1'
  import { sanitizeHighlight, searchNoteHighlights, type SearchHit } from '../../components/document-list/document-card-large/search-hit'
  import Icon from '../components/Icon.svelte'

  let { doc }: { doc: Document } = $props()
  const hit = $derived((doc as Document & { __search_hit__?: SearchHit | null }).__search_hit__)
  const text = $derived(sanitizeHighlight(hit?.highlights?.trim()))
  const notes = $derived(searchNoteHighlights({ __search_hit__: hit }))
</script>

<!-- sanitizeHighlight only lets the marks through, everything else is escaped -->
{#if text}<p class="match">{@html text}</p>{/if}
{#each notes as n, i (i)}<p class="match"><span title={t('common.notes')}><Icon name="chat-square-text" /></span> {@html sanitizeHighlight(n)}</p>{/each}

<style>
  .match {
    display: -webkit-box;
    margin-top: 3px;
    overflow: hidden;
    color: var(--d2-text-2);
    font-size: var(--d2-fs-sm);
    line-height: 1.4;
    white-space: normal;
    overflow-wrap: anywhere;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 2;
    line-clamp: 2;
  }
  .match :global(b),
  .match :global(.match) {
    padding: 0 1px;
    border-radius: 2px;
    background: var(--d2-accent-soft);
    color: var(--d2-accent-text);
    font-weight: 600;
  }
</style>
