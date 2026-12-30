<!-- Open documents as tabs above the document (docs/DESIGN2.md §4.3a). A list of buttons, not an ARIA tablist: every
     entry has its own close button. Middle click or Delete closes, double click keeps a preview tab. Right click (keyboard:
     menu key or Shift+F10) opens a menu for closing several. -->
<script lang="ts">
  import { t } from '../../lib/i18n'
  import { docTabs } from '../stores/doctabs.svelte'
  import { ws } from '../stores/workspace.svelte'
  import Icon from '../components/Icon.svelte'
  import Menu from '../components/Menu.svelte'
  import { tabsToClose } from '../lib/doctabs'

  // `home`: first tab that leads back to the table, which has no place beside a document
  let { home = undefined }: { home?: { label: string; icon: string } } = $props()
  let list: HTMLUListElement | undefined = $state()
  const active = $derived(ws.ctx.activeId)
  const name = (id: number, title: string) => title || ws.docs.find((d) => d.id === id)?.title || `#${id}`

  $effect(() => {
    void docTabs.tabs.length
    if (active) list?.querySelector(`[data-tab="${active}"]`)?.scrollIntoView({ block: 'nearest', inline: 'nearest' })
  })

  /** Close and keep the keyboard focus in the row */
  function close(id: number, i: number, focus: boolean) {
    ws.close(id)
    if (focus) setTimeout(() => list?.querySelectorAll<HTMLElement>('.name')[Math.min(i, docTabs.tabs.length - 1)]?.focus(), 0)
  }
  function closeAll() {
    ws.closeMany(docTabs.tabs.map((x) => x.id), null)
  }

  let menu = $state<{ id: number; x: number; y: number } | null>(null)
  const menuTab = $derived(menu && docTabs.tabs.find((x) => x.id === menu?.id))
  const groups = $derived(
    menu
      ? ([
          ['others', 'm.app.close_others'],
          ['left', 'm.app.close_left'],
          ['right', 'm.app.close_right'],
        ] as const).map(([which, label]) => ({ which, label, ids: tabsToClose(docTabs.tabs, menu!.id, which) }))
      : [],
  )
  function openMenu(e: MouseEvent, id: number) {
    e.preventDefault()
    const name = (e.currentTarget as HTMLElement).querySelector<HTMLElement>('.name')
    name?.focus({ preventScroll: true })
    // opened from the keyboard, some browsers give no position
    const r = name?.getBoundingClientRect()
    menu = { id, x: e.clientX || (r?.left ?? 0) + 12, y: e.clientY || (r?.bottom ?? 0) }
  }
  function closeOne(id: number) {
    menu = null
    close(id, docTabs.tabs.findIndex((x) => x.id === id), true)
  }
  function closeGroup(ids: number[], keep: number) {
    menu = null
    ws.closeMany(ids, keep)
    setTimeout(() => list?.querySelector<HTMLElement>(`[data-tab="${keep}"] .name`)?.focus(), 0)
  }
</script>

<nav class="doctabs" aria-label={t('frame.open_documents')} id="d2-doctabs">
  {#if home}
    <button type="button" class="home" class:active={!active} id="d2-doctabs-home" aria-current={active ? undefined : 'page'} title={home.label} onclick={() => ws.show(null)}><Icon name={home.icon} /><span>{home.label}</span></button>
  {/if}
  <ul bind:this={list}>
    {#each docTabs.tabs as x, i (x.id)}
      {@const title = name(x.id, x.title)}
      <li class:active={x.id === active} class:preview={x.preview} data-tab={x.id} oncontextmenu={(e) => openMenu(e, x.id)}>
        <button
          type="button"
          class="name"
          aria-current={x.id === active ? 'page' : undefined}
          title={x.preview ? `${title}\n${t('m.app.keep_tab')}` : title}
          onclick={() => ws.show(x.id)}
          ondblclick={() => docTabs.open(x.id)}
          onmousedown={(e) => e.button === 1 && e.preventDefault()}
          onauxclick={(e) => e.button === 1 && close(x.id, i, false)}
          onkeydown={(e) => {
            if (e.key === 'Delete') {
              e.preventDefault()
              close(x.id, i, true)
            }
          }}>{title}</button>
        <button type="button" class="x" aria-label="{t('common.close')}: {title}" title={t('common.close')} onclick={(e) => close(x.id, i, e.detail === 0)}><Icon name="x-lg" size="0.75rem" /></button>
      </li>
    {/each}
  </ul>
  {#if docTabs.tabs.length > 1}
    <button type="button" class="d2-btn sm" id="d2-doctabs-close-all" onclick={closeAll}>{t('frame.close_all')}</button>
  {/if}
  {#if menu && menuTab}
    {@const id = menuTab.id}
    <Menu label={name(id, menuTab.title)} at={menu} onclose={() => (menu = null)}>
      <button type="button" role="menuitem" class="d2-menu-item" id="d2-tabmenu-close" onclick={() => closeOne(id)}>{t('common.close')}</button>
      {#each groups as g (g.which)}
        <button type="button" role="menuitem" class="d2-menu-item" id="d2-tabmenu-{g.which}" disabled={!g.ids.length} onclick={() => closeGroup(g.ids, id)}>{t(g.label)}</button>
      {/each}
      <div class="d2-menu-sep" role="separator"></div>
      <button type="button" role="menuitem" class="d2-menu-item" id="d2-tabmenu-all" onclick={() => ((menu = null), closeAll())}>{t('frame.close_all')}</button>
    </Menu>
  {/if}
</nav>

<style>
  .doctabs {
    display: flex;
    align-items: center;
    gap: var(--d2-s1);
    flex: none;
    min-width: 0;
    height: 40px;
    padding-right: var(--d2-s2);
    border-bottom: 1px solid var(--d2-border);
    background: var(--d2-bg);
  }
  ul {
    display: flex;
    align-self: stretch;
    flex: 1;
    min-width: 0;
    margin: 0;
    padding: 0;
    list-style: none;
    overflow-x: auto;
    scrollbar-width: thin;
  }
  li {
    position: relative;
    display: flex;
    align-items: center;
    flex: 0 1 200px;
    min-width: 112px;
    padding-right: var(--d2-s1);
    border-right: 1px solid var(--d2-border);
    color: var(--d2-text-2);
  }
  .home {
    position: relative;
    display: flex;
    align-items: center;
    align-self: stretch;
    gap: 6px;
    flex: none;
    max-width: 220px;
    margin-right: calc(-1 * var(--d2-s1));
    padding: 0 var(--d2-s3);
    border: 0;
    border-right: 1px solid var(--d2-border);
    background: none;
    color: var(--d2-text-2);
    font: inherit;
    cursor: pointer;
  }
  .home span {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .home:focus-visible {
    outline: 2px solid var(--d2-accent);
    outline-offset: -2px;
  }
  .home:hover {
    background: var(--d2-surface-2);
  }
  .home.active {
    background: var(--d2-surface);
    color: var(--d2-text);
    font-weight: 600;
  }
  .home.active::before {
    content: '';
    position: absolute;
    inset: 0 0 auto;
    height: 2px;
    background: var(--d2-accent);
  }
  li:hover {
    background: var(--d2-surface-2);
  }
  li.active {
    background: var(--d2-surface);
    color: var(--d2-text);
  }
  li.active::before {
    content: '';
    position: absolute;
    inset: 0 0 auto;
    height: 2px;
    background: var(--d2-accent);
  }
  button.name,
  button.x {
    border: 0;
    background: none;
    color: inherit;
    font: inherit;
    cursor: pointer;
  }
  .name {
    flex: 1;
    align-self: stretch;
    min-width: 0;
    padding: 0 var(--d2-s1) 0 var(--d2-s3);
    overflow: hidden;
    text-align: left;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .active .name {
    font-weight: 600;
  }
  .preview .name {
    font-style: italic;
  }
  .name:focus-visible {
    outline: 2px solid var(--d2-accent);
    outline-offset: -2px;
  }
  .x {
    display: grid;
    place-items: center;
    flex: none;
    width: 24px;
    height: 24px;
    border-radius: var(--d2-r1);
  }
  .x:hover {
    background: var(--d2-surface-3);
  }
</style>
