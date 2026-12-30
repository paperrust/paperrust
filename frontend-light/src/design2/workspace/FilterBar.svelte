<!-- Filter bar of the workspace (docs/DESIGN2-ENTWIRREN.md §5–6): search (title & content, with AI on with a line
     "Ask question: …"), filters as chips (tags, correspondent, document type, storage path, fields, date, permissions),
     sorting. Chips wrap (no horizontal scrolling); on the phone behind the "Filter" button. -->
<script lang="ts">
  import { t } from '../../lib/i18n'
  import { data } from '../../stores/data.svelte'
  import { DOCUMENT_SORT_FIELDS } from '../../stores/listView.svelte'
  import { session, SETTINGS_KEYS } from '../../stores/settings.svelte'
  import { router } from '../../router.svelte'
  import { ui } from '../stores/ui.svelte'
  import { ws } from '../stores/workspace.svelte'
  import { OBJ_RULES, clearIdSelection, clearObjects, getIdSelection, getObjects, getText, noneRule, setText, type ObjKind } from '../lib/filters'
  import { OWNER_MODES, activeFilterCount, getFieldQuery, getOwnerMode, queryFieldIds, remainingRules, setFieldQuery, setOwnerMode, type OwnerMode } from '../lib/filterbar'
  import { RELATIVE_DATES, clearMoreLike, getDateFilter, getExcluded, getMoreLike, getTagMode, moreCount, setExcluded, setTagMode, tagRule, type DateKind, type TagMode } from '../lib/filter-extra'
  import { docTitles } from '../stores/doc-titles.svelte'
  import { listMode } from '../stores/listmode.svelte'
  import { fullLocale } from '../../lib/i18n'
  import DateFilter from './DateFilter.svelte'
  import MoreFilters from './MoreFilters.svelte'
  import { getNotesText } from '../lib/filter-extra'
  import { askPath } from '../lib/palette'
  import ObjectPicker from '../components/ObjectPicker.svelte'
  import Icon from '../components/Icon.svelte'
  import Menu from '../components/Menu.svelte'

  let text = $state(getText(ws.state.rules))
  let lastRules = ws.state.rules
  $effect(() => {
    // Query changed (back, saved view) → update the input field
    if (ws.state.rules !== lastRules) {
      lastRules = ws.state.rules
      if (document.activeElement?.id !== 'd2-filter-text') text = getText(ws.state.rules)
    }
  })
  // notes, too: the search of the list decides, without one the last choice of the user
  const notesOn = $derived(session.get(SETTINGS_KEYS.NOTES_ENABLED) && session.can('view', 'note'))
  let notesChoice = $state<boolean | null>(null)
  const withNotes = $derived(getText(ws.state.rules) ? !!getNotesText(ws.state.rules) : !!notesOn && (notesChoice ?? listMode.searchNotes))
  const searchLabel = $derived(withNotes ? t('m.workspace.search_title_content_notes') : t('m.workspace.search_title_content'))
  function toggleNotes() {
    const on = !withNotes
    if (timer) clearTimeout(timer)
    notesChoice = on
    listMode.setSearchNotes(on)
    if (text.trim()) ws.apply({ rules: setText(ws.state.rules, text, on) })
  }
  let timer: ReturnType<typeof setTimeout> | null = null
  function onText() {
    if (timer) clearTimeout(timer)
    timer = setTimeout(() => ws.apply({ rules: setText(ws.state.rules, text, withNotes) }), 350)
  }

  const opts = (m: Map<number, { id: number; name: string; color?: string }>) => [...m.values()].map((o) => ({ id: o.id, name: o.name, color: o.color })).sort((a, b) => a.name.localeCompare(b.name))
  const KINDS: { kind: ObjKind; label: string; icon: string; src: () => Map<number, any>; none: boolean }[] = [
    { kind: 'tags', label: t('common.tags'), icon: 'tag', src: () => data.tags, none: true },
    { kind: 'correspondent', label: t('common.correspondent'), icon: 'person', src: () => data.correspondents, none: true },
    { kind: 'document_type', label: t('common.document_type'), icon: 'file-earmark-text', src: () => data.documentTypes, none: true },
    { kind: 'storage_path', label: t('common.storage_path'), icon: 'folder', src: () => data.storagePaths, none: true },
  ]
  // tags: all of them or any of them; the rules only tell once a tag is chosen
  let tagMode = $state<TagMode>(getTagMode(ws.state.rules))
  $effect(() => {
    if (getObjects(ws.state.rules, 'tags').some((x) => x !== null)) tagMode = getTagMode(ws.state.rules)
  })
  function changeTagMode(m: TagMode) {
    tagMode = m
    if (getTagMode(ws.state.rules) !== m) ws.apply({ rules: setTagMode(ws.state.rules, m) })
  }
  function toggleExcluded(kind: ObjKind, id: number) {
    const now = getExcluded(ws.state.rules, kind)
    const rest = getObjects(ws.state.rules, kind).filter((x) => x !== id)
    setObjects(kind, rest, now.includes(id) ? now.filter((x) => x !== id) : [...now, id])
  }
  function setObjects(kind: ObjKind, next: (number | null)[], excluded = getExcluded(ws.state.rules, kind).filter((x) => !next.includes(x))) {
    let rules = setExcluded(clearObjects(ws.state.rules, kind), kind, excluded)
    for (const id of next) {
      if (id === null) {
        const nr = noneRule(kind)
        if (nr) rules = [...rules, nr]
      }
      else rules = [...rules, { rule_type: kind === 'tags' ? tagRule(tagMode) : OBJ_RULES[kind].any, value: String(id) }]
    }
    ws.apply({ rules })
  }

  let dateOpen = $state(false)
  let sortOpen = $state(false)
  function dateText(kind: DateKind): string {
    const f = getDateFilter(ws.state.rules, kind)
    if (f.relative) return t(RELATIVE_DATES.find((x) => x.q === f.relative)!.label)
    return f.from || f.to ? `${f.from || '…'} – ${f.to || '…'}` : ''
  }
  const dates = $derived([dateText('created'), dateText('added') && `${t('common.added')}: ${dateText('added')}`].filter(Boolean).join(', '))
  let moreOpen = $state(false)
  const moreN = $derived(moreCount(ws.state.rules))
  const similarTo = $derived(getMoreLike(ws.state.rules))
  $effect(() => {
    if (similarTo) docTitles.ensure([similarTo])
  })
  const others = $derived(remainingRules(ws.state.rules))
  // temporary selection of single documents ("open sources" in the assistant)
  const selection = $derived(getIdSelection(ws.state.rules))
  const active = $derived(ws.state.rules.length > 0)
  // relevance only for searches; a custom field or storage path can come from the table
  const sortFields = $derived([
    ...(ws.hasRelevance() ? [{ field: 'score', name: 'list.search_score' }] : []),
    ...DOCUMENT_SORT_FIELDS,
    ...(ws.state.sortField === 'storage_path__name' ? [{ field: 'storage_path__name', name: 'common.storage_path' }] : []),
  ])
  const sortedField = $derived(data.customFields.find((f) => ws.state.sortField === `custom_field_${f.id}`))
  const sortName = $derived(sortedField?.name ?? t(sortFields.find((f) => f.field === ws.state.sortField)?.name ?? ws.state.sortField))
  const me = $derived<number | null>(session.data?.user?.id ?? null)

  // Fields: conditions on custom fields (FieldFilter.svelte, loaded when the menu opens)
  const fieldQuery = $derived(getFieldQuery(ws.state.rules))
  const fieldNames = $derived(queryFieldIds(fieldQuery).map((id) => data.customFields.find((f) => f.id === id)?.name ?? `#${id}`))
  let fieldsOpen = $state(false)
  const loadFieldFilter = () => Promise.all([import('./FieldFilter.svelte'), fullLocale()]).then(([m]) => m.default)

  // Saved views: change the filter of the open one, or save the current list
  let saveOpen = $state(false)
  const canSave = $derived(
    session.can('add', 'savedview') || (ws.viewId !== null && session.can('change', 'savedview')),
  )
  const showSave = $derived(canSave && ws.ctx.kind !== 'folder' && (ws.ctx.kind === 'view' ? listMode.dirty : ws.rulesToSave().length > 0 || ws.viewId !== null || listMode.mode === 'table'))
  const loadSave = () => Promise.all([import('./SaveView.svelte'), fullLocale()]).then(([m]) => m.default)

  // Permissions (owner/shared), rules like the classic UI
  let rightsOpen = $state(false)
  const ownerMode = $derived(getOwnerMode(ws.state.rules, me))
  const OWNER_LABEL: Record<OwnerMode, string> = {
    all: 'common.all',
    mine: 'filter.documents',
    shared_with_me: 'filter.shared_3',
    shared_by_me: 'filter.shared_2',
    unowned: 'ui.unowned',
    custom: 'm.workspace.rights_custom',
  }
  const modes = $derived(OWNER_MODES.filter((m) => me != null || m === 'all' || m === 'unowned'))

  // Phone: filters behind a button (counter = set filter groups)
  let filtersOpen = $state(false)
  const filterCount = $derived(activeFilterCount(ws.state.rules, me))

  // "Ask question: …" below the search field (only with AI on), opens the answer view
  const aiOn = $derived(!!session.get(SETTINGS_KEYS.AI_ENABLED))
  let textFocus = $state(false)
  let askLink = $state<HTMLAnchorElement>()
  const showAsk = $derived(aiOn && textFocus && text.trim().length > 0)
  function onTextKey(e: KeyboardEvent) {
    if (e.key === 'Enter') {
      if (timer) clearTimeout(timer)
      ws.apply({ rules: setText(ws.state.rules, text, withNotes) })
    } else if (e.key === 'ArrowDown' && showAsk) {
      e.preventDefault()
      askLink?.focus()
    } else if (e.key === 'Escape' && showAsk) {
      textFocus = false
    }
  }
  function onSearchFocusOut(e: FocusEvent) {
    const box = e.currentTarget as HTMLElement
    if (!box.contains(e.relatedTarget as Node | null)) textFocus = false
  }
</script>

<div class="bar">
  <div class="top">
    <div class="search" onfocusin={() => (textFocus = true)} onfocusout={onSearchFocusOut}>
      <Icon name="search" />
      <input id="d2-filter-text" type="search" class="d2-input" placeholder={searchLabel} aria-label={searchLabel} bind:value={text} oninput={onText} onkeydown={onTextKey} autocomplete="off" />
      {#if showAsk}
        <a class="ask" id="d2-filter-ask" bind:this={askLink} href={router.href(askPath(text))} onkeydown={(e) => { if (e.key === 'ArrowUp') { e.preventDefault(); document.getElementById('d2-filter-text')?.focus() } }}>
          <Icon name="stars" /><span>{t('m.ui.ask_question', { PH: text.trim() })}</span>
        </a>
      {/if}
    </div>
    {#if ui.mobile}
      <button class="d2-btn sm" id="d2-filter-toggle" aria-expanded={filtersOpen} aria-controls="d2-filter-chips" onclick={() => (filtersOpen = !filtersOpen)}>
        <Icon name="funnel" /><span>{t('common.filter')}</span>{#if filterCount}<span class="d2-badge">{filterCount}</span>{/if}
      </button>
    {/if}
    <div class="pop sort">
      <button class="d2-btn sm" aria-expanded={sortOpen} onclick={() => (sortOpen = !sortOpen)} aria-label={t('m.workspace.sort', { PH: sortName })} id="d2-sort">
        <Icon name={ws.state.sortReverse ? 'sort-down' : 'sort-up'} /><span class="sn">{sortName}</span>
      </button>
      {#if sortOpen}
        <Menu onclose={() => (sortOpen = false)} label={t('common.sort')} width="220px">
          {#each sortFields as f (f.field)}
            <button class="d2-menu-item" aria-pressed={ws.state.sortField === f.field} onclick={() => { ws.apply({ sortField: f.field }); sortOpen = false }}>
              <span class="ck">{#if ws.state.sortField === f.field}<Icon name="check2" />{/if}</span>{t(f.name)}
            </button>
          {/each}
          <div class="d2-menu-sep"></div>
          <button class="d2-menu-item" onclick={() => ws.apply({ sortReverse: !ws.state.sortReverse })}><Icon name={ws.state.sortReverse ? 'sort-up' : 'sort-down'} />{ws.state.sortReverse ? t('m.workspace.ascending') : t('m.workspace.descending')}</button>
        </Menu>
      {/if}
    </div>
  </div>
  {#if !ui.mobile || filtersOpen}
    <div class="chips" id="d2-filter-chips" role="group" aria-label={t('common.filter')}>
      {#if notesOn}
        <button class="chipbtn" class:on={withNotes} id="d2-filter-notes" aria-pressed={withNotes} title={t('m.workspace.search_notes_hint')} onclick={toggleNotes}><Icon name="chat-square-text" /><span>{t('m.workspace.search_notes')}</span></button>
      {/if}
      {#if selection.length}
        <button class="chipbtn on" id="d2-filter-selection" title={t('m.workspace.selection_remove')} aria-label={`${t('m.workspace.selection_from_assistant', { PH: selection.length })} – ${t('m.workspace.selection_remove')}`} onclick={() => ws.apply({ rules: clearIdSelection(ws.state.rules) })}>
          <Icon name="stars" /><span>{t('m.workspace.selection_from_assistant', { PH: selection.length })}</span><Icon name="x-lg" />
        </button>
      {/if}
      {#if similarTo}
        <button class="chipbtn on" id="d2-filter-similar" title={t('common.remove', { PH: t('m.workspace.similar_to', { PH: docTitles.get(similarTo) }) })} onclick={() => ws.apply({ rules: clearMoreLike(ws.state.rules) })}>
          <Icon name="files" /><span>{t('m.workspace.similar_to', { PH: docTitles.get(similarTo) })}</span><Icon name="x-lg" />
        </button>
      {/if}
      {#snippet tagModes()}
        <div class="seg" role="group" aria-label={t('common.tags')}>
          {#each ['all', 'any'] as const as m (m)}<button type="button" id="d2-tagmode-{m}" aria-pressed={tagMode === m} onclick={() => changeTagMode(m)}>{m === 'all' ? t('m.workspace.tags_all') : t('m.workspace.tags_any')}</button>{/each}
        </div>
      {/snippet}
      {#each KINDS as k (k.kind)}
        <ObjectPicker variant="chip" label={k.label} icon={k.icon} multi allowNone={k.none} options={opts(k.src())} selected={getObjects(ws.state.rules, k.kind)} excluded={getExcluded(ws.state.rules, k.kind)} onexclude={(id) => toggleExcluded(k.kind, id)} onclear={() => setObjects(k.kind, [], [])} head={k.kind === 'tags' ? tagModes : undefined} onchange={(next) => setObjects(k.kind, next)} id={'d2-filter-' + k.kind} />
      {/each}
      {#if data.customFields.length || fieldQuery}
        <div class="pop">
          <button class="chipbtn" class:on={!!fieldQuery} aria-expanded={fieldsOpen} onclick={() => (fieldsOpen = !fieldsOpen)} id="d2-filter-fields">
            <Icon name="card-text" /><span>{fieldNames.length ? `${t('m.workspace.fields')}: ${fieldNames.join(', ')}` : fieldQuery ? t('m.workspace.fields_query') : t('m.workspace.fields')}</span><Icon name="chevron-down" />
          </button>
          {#if fieldsOpen}
            {#await loadFieldFilter() then FieldFilter}
              <Menu onclose={() => (fieldsOpen = false)} label={t('m.workspace.fields')} align="left" width="min(480px, calc(100vw - 16px))">
                <FieldFilter value={fieldQuery} onchange={(q) => ws.apply({ rules: setFieldQuery(ws.state.rules, q) })} />
                {#if fieldQuery}
                  <div class="d2-menu-sep"></div>
                  <button type="button" class="d2-menu-item" id="d2-filter-fields-clear" onclick={() => { fieldsOpen = false; setTimeout(() => ws.apply({ rules: setFieldQuery(ws.state.rules, null) })) }}><Icon name="x-circle" />{t('common.clear')}</button>
                {/if}
              </Menu>
            {/await}
          {/if}
        </div>
      {/if}
      <div class="pop">
        <button class="chipbtn" class:on={!!dates} aria-expanded={dateOpen} onclick={() => (dateOpen = !dateOpen)} id="d2-filter-date">
          <Icon name="calendar3" /><span>{dates || t('common.date')}</span><Icon name="chevron-down" />
        </button>
        {#if dateOpen}
          <Menu onclose={() => (dateOpen = false)} label={t('common.date')} align="left" width="320px"><DateFilter /></Menu>
        {/if}
      </div>
      <div class="pop">
        <button class="chipbtn" class:on={ownerMode !== 'all'} aria-expanded={rightsOpen} onclick={() => (rightsOpen = !rightsOpen)} id="d2-filter-rights">
          <Icon name="eye" /><span>{ownerMode === 'all' ? t('m.workspace.rights') : `${t('m.workspace.rights')}: ${t(OWNER_LABEL[ownerMode])}`}</span><Icon name="chevron-down" />
        </button>
        {#if rightsOpen}
          <Menu onclose={() => (rightsOpen = false)} label={t('m.workspace.rights')} align="left" width="240px">
            {#each modes as m (m)}
              <button class="d2-menu-item" aria-pressed={ownerMode === m} onclick={() => { ws.apply({ rules: setOwnerMode(ws.state.rules, m, me) }); rightsOpen = false }}>
                <span class="ck">{#if ownerMode === m}<Icon name="check2" />{/if}</span>{t(OWNER_LABEL[m])}
              </button>
            {/each}
          </Menu>
        {/if}
      </div>
      <div class="pop">
        <button class="chipbtn" class:on={moreN > 0} aria-expanded={moreOpen} onclick={() => (moreOpen = !moreOpen)} id="d2-filter-more">
          <Icon name="sliders" /><span>{t('m.workspace.more_filters')}{moreN ? `: ${moreN}` : ''}</span><Icon name="chevron-down" />
        </button>
        {#if moreOpen}
          <Menu onclose={() => (moreOpen = false)} label={t('m.workspace.more_filters')} align="left" width="320px"><MoreFilters /></Menu>
        {/if}
      </div>
      {#if others.length}
        <span class="d2-chip" title={t('m.workspace.further_rules_view_quick')}>{t('m.workspace.rules', { PH: others.length })}</span>
      {/if}
      {#if active}
        <button class="d2-btn sm" id="d2-filter-reset" onclick={() => ws.apply({ rules: [] })}><Icon name="arrow-counterclockwise" />{t('common.reset')}</button>
      {/if}
      {#if ws.ctx.kind === 'view' && ws.baseRules().length}
        <button class="d2-btn sm" id="d2-view-edit" title={t('m.workspace.view_edit_hint')} onclick={() => ws.apply({})}><Icon name="pencil" />{t('m.workspace.view_edit')}</button>
      {/if}
      {#if showSave}
        <button class="d2-btn sm" id="d2-view-save" onclick={() => (saveOpen = true)}><Icon name="bookmark" />{t('m.workspace.view_save')}</button>
      {/if}
    </div>
  {/if}
</div>
{#if saveOpen}
  {#await loadSave() then SaveView}<SaveView onclose={() => (saveOpen = false)} />{/await}
{/if}

<style>
  .bar {
    container: filterbar / inline-size;
    display: flex;
    flex-direction: column;
    gap: var(--d2-s2);
    padding: var(--d2-s3) var(--d2-s3) var(--d2-s2);
    border-bottom: 1px solid var(--d2-border);
  }
  .top {
    display: flex;
    align-items: center;
    gap: var(--d2-s2);
  }
  .search {
    position: relative;
    flex: 1 1 auto;
    min-width: 0;
    color: var(--d2-text-3);
  }
  .search > :global(.d2-ico) {
    position: absolute;
    left: 10px;
    top: 50%;
    transform: translateY(-50%);
  }
  .search input {
    padding-left: 32px;
  }
  .ask {
    position: absolute;
    top: calc(100% + 4px);
    left: 0;
    right: 0;
    z-index: 30;
    display: flex;
    align-items: center;
    gap: var(--d2-s2);
    padding: 8px var(--d2-s3);
    border: 1px solid var(--d2-border);
    border-radius: var(--d2-r2);
    background: var(--d2-surface);
    box-shadow: var(--d2-shadow-2);
    color: var(--d2-text);
    font-size: var(--d2-fs-sm);
    text-decoration: none;
  }
  .ask:hover,
  .ask:focus-visible {
    background: var(--d2-accent-soft);
    color: var(--d2-accent-text);
  }
  .ask span {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* wrap instead of scrolling horizontally (docs/DESIGN2-ENTWIRREN.md §6) */
  .chips {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .chips > :global(*) {
    flex: none;
    max-width: 100%;
  }
  .pop {
    position: relative;
  }
  .sort {
    flex: none;
  }
  .sn {
    max-width: 110px;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .chipbtn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    max-width: 260px;
    height: 30px;
    padding: 0 10px;
    border: 1px solid var(--d2-border-strong);
    border-radius: var(--d2-r-pill);
    background: var(--d2-surface);
    color: var(--d2-text-2);
    font-size: var(--d2-fs-sm);
    font-weight: 500;
    cursor: pointer;
  }
  .chipbtn span {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* beside an open document the list is narrow: without the pictures three filters fit in a row */
  @container filterbar (max-width: 460px) {
    .chipbtn {
      padding: 0 8px;
      gap: 4px;
    }
    .chipbtn > :global(.d2-ico:first-child) {
      display: none;
    }
  }
  .chipbtn.on {
    border-color: var(--d2-accent);
    background: var(--d2-accent-soft);
    color: var(--d2-accent-text);
  }
  .seg {
    display: flex;
    gap: 2px;
    margin-top: var(--d2-s1);
    padding: 2px;
    border-radius: var(--d2-r1);
    background: var(--d2-surface-2);
  }
  .seg button {
    flex: 1;
    min-height: 26px;
    border: 0;
    border-radius: 5px;
    background: transparent;
    color: var(--d2-text-2);
    font-size: var(--d2-fs-sm);
    cursor: pointer;
  }
  .seg button[aria-pressed='true'] {
    background: var(--d2-surface);
    color: var(--d2-text);
    font-weight: 600;
    box-shadow: var(--d2-shadow-1);
  }
  .ck {
    display: inline-flex;
    width: 1em;
  }
</style>
