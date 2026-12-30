<!-- Sidebar, one surface with the top bar (docs/DESIGN2.md §3–4): home, inbox, all documents, AI assistant (only
     with AI on), saved views ("in sidebar"), groups that open (lib/nav-sections.ts):
     automation, attributes, organize, system; at the bottom user menu and settings. No quick filters.
     ≥ 1100 px with labels (collapse button in the top bar; width adjustable at the edge, both stored per browser),
     768–1099 px as icon bar, < 768 px as drawer. -->
<script lang="ts">
  import { onMount, tick } from 'svelte'
  import { t } from '../../lib/i18n'
  import { router } from '../../router.svelte'
  import { data } from '../../stores/data.svelte'
  import { session, SETTINGS_KEYS } from '../../stores/settings.svelte'
  import { consumerStatus } from '../../stores/uploads.svelte'
  import { ui } from '../stores/ui.svelte'
  import { counts } from '../stores/counts.svelte'
  import { aiStatus } from '../ai/status.svelte'
  import { stateFromQuery } from '../lib/filters'
  import Icon from './Icon.svelte'
  import UserMenu from './UserMenu.svelte'
  import { fitNavWidth, NAV_WIDTH } from '../lib/navrail'
  import { allowedSections, sectionFor, visibleSections, type SectionDef } from '../manage/sections'
  import { NAV_GROUPS, SECTION_DEFS } from '../lib/nav-sections'
  import { sections } from '../stores/sections.svelte'
  import Menu from './Menu.svelte'
  import { SYMBOL } from '../lib/icons'
  import { foldersEnabled } from '../api/folders'

  const rail = $derived(ui.rail)
  const isActive = (p: string) => router.path === p || router.path.startsWith(p + '/')
  const inList = $derived(router.path === 'documents' || /^documents\/\d+/.test(router.path))
  const listRules = $derived(inList ? stateFromQuery(router.query).rules : null)
  const aiOn = $derived(aiStatus.enabled || !!session.get(SETTINGS_KEYS.AI_ENABLED))
  // folder view (optional, Settings → Appearance): own nav item only when switched on
  const foldersOn = $derived(foldersEnabled(session.settings) && session.can('view', 'document'))
  // Groups: automation, attributes, organize, system – only entries this user may open, no empty group
  const current = $derived(sectionFor(allowedSections(SECTION_DEFS, sections.viewer), router.path))
  const shown = $derived(visibleSections(SECTION_DEFS, sections.viewer))
  const groups = $derived(NAV_GROUPS.map((g) => ({ ...g, items: shown.filter((s) => s.area === g.area) })).filter((g) => g.items.length))
  const idOf = (s: SectionDef) => 'd2-nav-' + s.path.replace(/\//g, '-')
  /** open AI suggestions */
  const countOf = (s: SectionDef) => (s.aiOnly ? aiStatus.pending : null)
  /** user settings; settings/system belongs to System → Configuration */
  const inSettings = $derived(isActive('settings') && !isActive('settings/system'))
  /** icon bar: group whose entries are shown as a menu */
  let railGroup = $state<string | null>(null)
  async function toggle(id: string) {
    ui.toggleGroup(id)
    await tick()
    // a group near the lower edge opens into view
    document.getElementById(`d2-nav-${id}-list`)?.scrollIntoView({ block: 'nearest' })
  }

  // Width: drag the edge, or arrow keys on it; double click = as wide as the labels need
  let dragging = $state(false)
  function dragStart(e: PointerEvent) {
    if (e.button !== 0) return
    e.preventDefault()
    const grip = e.currentTarget as HTMLElement
    const offset = ui.navWidth - e.clientX
    grip.setPointerCapture(e.pointerId)
    dragging = true
    const move = (m: PointerEvent) => ui.setNavWidth(m.clientX + offset, false)
    const end = () => {
      dragging = false
      grip.removeEventListener('pointermove', move)
      grip.removeEventListener('lostpointercapture', end)
      ui.setNavWidth(ui.navWidth)
    }
    grip.addEventListener('pointermove', move)
    grip.addEventListener('lostpointercapture', end)
  }
  function gripKey(e: KeyboardEvent) {
    const to = { ArrowLeft: ui.navWidth - 16, ArrowRight: ui.navWidth + 16, Home: NAV_WIDTH.min, End: NAV_WIDTH.max }[e.key]
    if (to === undefined) return
    e.preventDefault()
    e.stopPropagation()
    ui.setNavWidth(to)
  }

  // Fit to the labels: all entries count, also in closed groups, so that opening one does not change the width.
  // Names of saved views do not, they wrap. Room for four digits, so that the counts do not change it either.
  let nav: HTMLElement
  let fontsReady = $state(false)
  const texts = $derived([
    { label: t('common.dashboard') },
    { label: t('common.inbox'), count: true },
    { label: t('common.all_documents'), count: true },
    ...(foldersOn ? [{ label: t('m.folders.title') }] : []),
    ...(aiOn ? [{ label: t('m.ui.ai_assistant') }] : []),
    ...groups.flatMap((g) => [{ label: t(g.label), arrow: true }, ...g.items.map((s) => ({ label: t(s.label), child: true }))]),
  ] as { label: string; count?: boolean; child?: boolean; arrow?: boolean }[])
  $effect(() => {
    const ctx = fontsReady ? document.createElement('canvas').getContext('2d') : null
    if (!ctx) return
    // the active entry is the bold one
    ctx.font = `600 ${getComputedStyle(nav).fontSize} ${getComputedStyle(nav).fontFamily}`
    const width = (s: string) => ctx.measureText(s).width
    ui.fitNav(fitNavWidth(texts.map((x) => ({ ...x, label: width(x.label), count: x.count ? width('9999') : undefined }))))
  })

  onMount(() => {
    void document.fonts.ready.then(() => (fontsReady = true))
    sections.load()
    counts.refresh()
    aiStatus.refresh()
    return consumerStatus.onDocumentConsumptionFinished(() => {
      counts.refresh()
      aiStatus.refresh()
    })
  })
  $effect(() => {
    void router.path
    if (ui.mobile) ui.navOpen = false
  })
</script>

{#snippet item(href: string, icon: string, label: string, active: boolean, count: number | null, id: string)}
  <a class="it" class:active {href} aria-current={active ? 'page' : undefined} title={rail || !id ? label : undefined} aria-label={rail ? label : undefined} id={id || undefined}>
    <Icon name={icon} size="1rem" />
    {#if !rail}<span class="lbl">{label}</span>{/if}
    {#if count !== null && !rail}<span class="cnt">{count}</span>{/if}
  </a>
{/snippet}

{#if ui.mobile && ui.navOpen}
  <div class="scrim" role="presentation" onclick={() => (ui.navOpen = false)}></div>
{/if}
<nav bind:this={nav} class="side d2-frame" id="d2-nav" class:rail class:drawer={ui.mobile} class:open={ui.navOpen} aria-label={t('m.ui.main_navigation')}>
  <div class="d2-scroll inner">
    <ul>
      <li>{@render item(router.href('dashboard'), 'grid-1x2', t('common.dashboard'), router.path === 'dashboard', null, 'd2-nav-overview')}</li>
      <li>{@render item(router.href('inbox'), 'inbox', t('common.inbox'), router.path === 'inbox', counts.inbox, 'd2-nav-inbox')}</li>
      <li>{@render item(router.href('documents'), 'files', t('common.all_documents'), inList && (!listRules || listRules.length === 0), counts.all, 'd2-nav-documents')}</li>
      {#if foldersOn}<li>{@render item(router.href('folders/unsorted'), 'folder2', t('m.folders.title'), isActive('folders'), null, 'd2-nav-folders')}</li>{/if}
      {#if aiOn}<li>{@render item(router.href('assistant'), 'stars', t('m.ui.ai_assistant'), router.path === 'assistant', null, 'd2-nav-assistant')}</li>{/if}
    </ul>

    {#if data.sidebarViews.length}
      {#if !rail}<h2 class="sec">{t('common.views')}</h2>{:else}<hr />{/if}
      <ul id="d2-nav-views">
        {#each data.sidebarViews as v (v.id)}
          <li>{@render item(router.href('view/' + v.id), 'bookmark', v.name, router.path === 'view/' + v.id, data.viewCounts[v.id] ?? null, '')}</li>
        {/each}
      </ul>
    {/if}

    {#if groups.length}
      <hr />
      <ul>
        {#each groups as g (g.id)}
          {@const on = current?.area === g.area}
          {@const count = g.items.map(countOf).find((n) => n !== null)}
          <li>
            {#if rail}
              <button class="it toggle" class:active={on} type="button" id="d2-nav-{g.id}" title={t(g.label)} aria-label={t(g.label)} aria-haspopup="menu" aria-expanded={railGroup === g.id} onclick={() => (railGroup = railGroup === g.id ? null : g.id)}>
                <Icon name={g.icon} size="1rem" />
              </button>
              {#if railGroup === g.id}
                <Menu label={t(g.label)} align="left" onclose={() => (railGroup = null)}>
                  <div class="d2-menu-label">{t(g.label)}</div>
                  {#each g.items as s (s.path)}
                    <a class="d2-menu-item" class:active={current?.path === s.path} role="menuitem" href={router.href(s.path)} aria-current={current?.path === s.path ? 'page' : undefined} id={idOf(s)} onclick={() => (railGroup = null)}><Icon name={s.icon} />{t(s.label)}{#if countOf(s) !== null}<span class="cnt">{countOf(s)}</span>{/if}</a>
                  {/each}
                </Menu>
              {/if}
            {:else}
              <button class="it toggle" class:active={on && !ui.openGroups[g.id]} type="button" id="d2-nav-{g.id}" aria-expanded={!!ui.openGroups[g.id]} aria-controls="d2-nav-{g.id}-list" onclick={() => toggle(g.id)}>
                <Icon name={g.icon} size="1rem" />
                <span class="lbl">{t(g.label)}</span>
                {#if count && !ui.openGroups[g.id]}<span class="cnt">{count}</span>{/if}
                <Icon name={ui.openGroups[g.id] ? 'chevron-down' : 'chevron-right'} size="0.75rem" />
              </button>
              {#if ui.openGroups[g.id]}
                <ul class="children" id="d2-nav-{g.id}-list" aria-labelledby="d2-nav-{g.id}">
                  {#each g.items as s (s.path)}
                    <li>{@render item(router.href(s.path), s.icon, t(s.label), current?.path === s.path, countOf(s), idOf(s))}</li>
                  {/each}
                </ul>
              {/if}
            {/if}
          </li>
        {/each}
      </ul>
    {/if}
  </div>
  <div class="bottom">
    <UserMenu />
    <a class="d2-btn ghost icon" class:active={inSettings} href={router.href('settings')} aria-current={inSettings ? 'page' : undefined} aria-label={t('m.settings.title')} title={t('m.settings.title')} id="d2-nav-settings"><Icon name="gear" size="1.125rem" /></a>
  </div>
  {#if !ui.mobile && !rail}
    <!-- A focusable separator is the ARIA pattern for an adjustable splitter -->
    <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
    <div class="grip" class:dragging id="d2-nav-resize" role="separator" tabindex="0" aria-orientation="vertical" aria-controls="d2-nav" aria-label={t('m.ui.resize_sidebar')} title={t('m.ui.resize_sidebar')} aria-valuemin={NAV_WIDTH.min} aria-valuemax={NAV_WIDTH.max} aria-valuenow={ui.navWidth} onpointerdown={dragStart} ondblclick={() => ui.setNavWidth(null)} onkeydown={gripKey}></div>
  {/if}
</nav>

<style>
  .side {
    position: relative;
    display: flex;
    flex-direction: column;
    min-height: 0;
    background: var(--d2-frame);
  }
  .inner {
    flex: 1;
    padding: var(--d2-s3) var(--d2-s2);
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .bottom {
    display: flex;
    align-items: center;
    gap: var(--d2-s1);
    padding: var(--d2-s2);
    border-top: 1px solid var(--d2-frame-border);
  }
  .rail .bottom {
    flex-direction: column;
  }
  .d2-menu-item.active,
  .bottom .active {
    background: var(--d2-accent-soft);
    color: var(--d2-accent-text);
  }
  .children {
    margin: 2px 0 0 var(--d2-s4);
    padding-left: var(--d2-s1);
    border-left: 1px solid var(--d2-frame-border);
  }
  .grip {
    position: absolute;
    top: 0;
    bottom: 0;
    right: -4px;
    z-index: 10;
    width: 8px;
    cursor: col-resize;
    touch-action: none;
  }
  .grip::after {
    content: '';
    position: absolute;
    inset: 0 3px;
  }
  .grip:hover::after,
  .grip:focus-visible::after,
  .grip.dragging::after {
    background: var(--d2-accent);
  }
  .grip:focus-visible {
    outline: none;
  }
  .sec {
    margin: var(--d2-s4) var(--d2-s2) var(--d2-s1);
    color: var(--d2-frame-text-3);
    font-size: var(--d2-fs-xs);
    font-weight: 600;
    letter-spacing: 0.04em;
    text-transform: uppercase;
  }
  hr {
    margin: var(--d2-s2);
    border: 0;
    border-top: 1px solid var(--d2-frame-border);
  }
  .it {
    display: flex;
    align-items: center;
    gap: var(--d2-s3);
    min-height: var(--d2-item-h);
    padding: 4px var(--d2-s2) 4px var(--d2-s3);
    border-radius: var(--d2-r1);
    color: var(--d2-text-2);
    font-weight: 500;
    text-decoration: none;
  }
  .toggle {
    width: 100%;
    border: 0;
    background: none;
    cursor: pointer;
    font: inherit;
    text-align: left;
  }
  .it:hover {
    background: var(--d2-frame-hover);
    color: var(--d2-text);
  }
  .it.active {
    background: var(--d2-accent-soft);
    color: var(--d2-accent-text);
    font-weight: 600;
  }
  .lbl {
    flex: 1;
    min-width: 0;
    /* too long for the width: up to three lines, long words are hyphenated */
    display: -webkit-box;
    overflow: hidden;
    line-height: 1.25;
    overflow-wrap: break-word;
    hyphens: auto;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 3;
    line-clamp: 3;
  }
  .cnt {
    color: var(--d2-frame-text-3);
    font-size: var(--d2-fs-xs);
    font-variant-numeric: tabular-nums;
  }
  .rail .it {
    justify-content: center;
    padding: 0;
    height: 40px;
  }
  .drawer {
    position: fixed;
    top: var(--d2-header-h);
    bottom: 0;
    left: 0;
    z-index: 50;
    width: min(300px, 86vw);
    transform: translateX(-100%);
    transition: transform 0.18s ease;
    background: var(--d2-frame);
    box-shadow: var(--d2-shadow-2);
    visibility: hidden;
  }
  .drawer.open {
    transform: none;
    visibility: visible;
  }
  .scrim {
    position: fixed;
    inset: var(--d2-header-h) 0 0 0;
    z-index: 49;
    background: var(--d2-overlay);
  }
</style>
