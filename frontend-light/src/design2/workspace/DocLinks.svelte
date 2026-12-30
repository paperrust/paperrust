<!-- Custom field "Document link": the linked documents with their titles, to open, remove and add (search by title). -->
<script lang="ts">
  import { t } from '../../lib/i18n'
  import { api } from '../../api/client'
  import { queryString } from '../../api/v1'
  import { router } from '../../router.svelte'
  import { docTitles } from '../stores/doc-titles.svelte'
  import Icon from '../components/Icon.svelte'
  import Menu from '../components/Menu.svelte'

  let { ids, self, label, disabled = false, onchange }: { ids: number[]; self: number; label: string; disabled?: boolean; onchange: (ids: number[]) => void } = $props()
  let open = $state(false)
  let q = $state('')
  let hits = $state<{ id: number; title: string; created: string }[] | null>(null)
  let failed = $state(false)
  $effect(() => docTitles.ensure(ids))

  let seq = 0
  let timer: ReturnType<typeof setTimeout> | undefined
  async function search() {
    const my = ++seq
    failed = false
    try {
      const r = await api.get<{ results: { id: number; title: string; created: string }[] }>(
        `/api/documents/${queryString({ page_size: 12, fields: 'id,title,created', ordering: q.trim() ? undefined : '-added', title_search: q.trim() || undefined })}`,
      )
      if (my === seq) hits = r.results
    } catch {
      if (my === seq) [hits, failed] = [[], true]
    }
  }
  function toggle() {
    open = !open
    q = ''
    hits = null
    if (open) void search()
  }
  const rest = $derived((hits ?? []).filter((d) => d.id !== self && !ids.includes(d.id)))
  function add(d: { id: number; title: string }) {
    docTitles.set(d.id, d.title)
    open = false
    onchange([...ids, d.id])
  }
</script>

<div class="links">
  {#each ids as id (id)}
    {@const title = docTitles.get(id)}
    <span class="link">
      <a href={router.href(`documents/${id}`)}><Icon name="file-earmark" /><span>{title}</span></a>
      {#if !disabled}<button type="button" aria-label={t('common.remove', { PH: title })} title={t('common.remove', { PH: title })} onclick={() => onchange(ids.filter((x) => x !== id))}><Icon name="x-lg" /></button>{/if}
    </span>
  {:else}
    {#if disabled}<span class="d2-muted">–</span>{/if}
  {/each}
  {#if !disabled}
    <div class="pop">
      <button type="button" class="d2-btn sm" aria-haspopup="menu" aria-expanded={open} aria-label="{label}: {t('m.workspace.link_add')}" data-link-add onclick={toggle}><Icon name="plus-circle" />{t('m.workspace.link_add')}</button>
      {#if open}
        <Menu onclose={() => (open = false)} {label} align="left" width="300px">
          <!-- svelte-ignore a11y_autofocus -->
          <input class="d2-input" type="search" bind:value={q} oninput={() => { clearTimeout(timer); timer = setTimeout(search, 250) }} onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); if (rest[0]) add(rest[0]) } }} placeholder={t('common.search')} aria-label={t('common.search')} autofocus autocomplete="off" />
          {#each rest as d (d.id)}
            <button type="button" class="d2-menu-item" onclick={() => add(d)}><Icon name="file-earmark" /><span class="nm">{d.title}</span></button>
          {:else}
            <p class="d2-muted">{failed ? t('common.error_while_loading_documents') : hits ? t('m.ui.no_results') : t('common.loading')}</p>
          {/each}
        </Menu>
      {/if}
    </div>
  {/if}
</div>

<style>
  .links {
    display: flex;
    flex: 1;
    flex-direction: column;
    align-items: flex-start;
    gap: 4px;
    min-width: 0;
  }
  .link {
    display: flex;
    align-items: center;
    gap: 2px;
    max-width: 100%;
    padding: 0 4px 0 8px;
    border: 1px solid var(--d2-border);
    border-radius: var(--d2-r1);
    background: var(--d2-surface-2);
    font-size: var(--d2-fs-sm);
  }
  a {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    min-height: 26px;
    color: var(--d2-text);
    text-decoration: none;
  }
  a:hover span {
    text-decoration: underline;
  }
  a span,
  .nm {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .link button {
    display: inline-flex;
    flex: none;
    padding: 6px;
    border: 0;
    background: none;
    color: var(--d2-text-2);
    font-size: 10px;
    cursor: pointer;
  }
  .pop {
    position: relative;
  }
  p {
    padding: var(--d2-s2);
    font-size: var(--d2-fs-sm);
  }
</style>
