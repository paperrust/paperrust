<!-- History (audit log, v1 /api/documents/{id}/history/). -->
<script lang="ts">
  import { t } from '../../lib/i18n'
  import { api } from '../../api/client'
  import type { AuditLogEntry } from '../../api/v1'
  import { historyAction, historyChanges, historyWhen } from '../lib/history'

  let { id }: { id: number } = $props()
  let entries = $state<AuditLogEntry[] | null>(null)
  let error = $state('')
  $effect(() => {
    const my = id
    entries = null
    error = ''
    api
      .getHistory(my)
      .then((r) => my === id && (entries = r))
      .catch((e) => (error = e?.status === 403 ? t('m.workspace.not_permission_view_history') : String(e?.message ?? e)))
  })
</script>

<div class="hist">
  {#if error}
    <p class="d2-muted">{error}</p>
  {:else if entries === null}
    <p class="d2-muted" aria-busy="true">{t('common.loading')}</p>
  {:else if entries.length === 0}
    <p class="d2-muted">{t('common.no_entries_found')}</p>
  {:else}
    <ol data-find>
      {#each entries as e (e.id)}
        <li>
          <div class="hd"><strong>{historyAction(e)}</strong><span class="d2-muted">{historyWhen(e)}</span></div>
          {#each historyChanges(e) as [k, v] (k)}
            <div class="ch"><span class="k">{k}</span><span class="v">{v}</span></div>
          {/each}
        </li>
      {/each}
    </ol>
  {/if}
</div>

<style>
  .hist {
    padding: var(--d2-s4);
  }
  ol {
    list-style: none;
    margin: 0;
    padding: 0 0 0 var(--d2-s4);
    border-left: 2px solid var(--d2-border);
  }
  li {
    position: relative;
    padding-bottom: var(--d2-s4);
  }
  li::before {
    content: '';
    position: absolute;
    left: calc(-1 * var(--d2-s4) - 6px);
    top: 5px;
    width: 10px;
    height: 10px;
    border-radius: 50%;
    background: var(--d2-accent);
  }
  .hd {
    display: flex;
    flex-wrap: wrap;
    gap: var(--d2-s2);
    font-size: var(--d2-fs-sm);
  }
  .ch {
    display: grid;
    grid-template-columns: 120px 1fr;
    gap: var(--d2-s2);
    font-size: var(--d2-fs-sm);
  }
  .k {
    color: var(--d2-text-3);
  }
  .v {
    word-break: break-word;
  }
</style>
