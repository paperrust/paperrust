<!-- Overview = modular home page (docs/DESIGN2-ENTWIRREN.md §4): every user chooses components and order
     ("Customize home page", stored in ui_settings `paperrust.home.widgets`). Components are loaded
     individually; "Question to the archive" appears only if AI is switched on. While customizing, a panel at the
     bottom switches components on/off and the components themselves are dragged to their place. -->
<script lang="ts">
  import { tick, type Component } from 'svelte'
  import { t, fullLocale } from '../../lib/i18n'
  import Icon from '../components/Icon.svelte'
  import { home } from '../home/home.svelte'
  import { toastService } from '../../stores/toasts.svelte'
  import { chartOf, dropTarget, moveWidgetBeside, setChart, toggleWidget, WIDE, type ChartKind, type WidgetEntry, type WidgetId } from '../home/widgets'

  type Loader = () => Promise<{ default: Component<any> }>
  const LOAD: Record<WidgetId, Loader> = {
    ask: () => import('../home/AskWidget.svelte'),
    deadlines: () => import('../home/DeadlinesWidget.svelte'),
    inbox: () => import('../home/InboxWidget.svelte'),
    recent: () => import('../home/RecentWidget.svelte'),
    views: () => import('../home/ViewsWidget.svelte'),
    year: () => import('../home/YearWidget.svelte'),
    stats: () => import('../home/StatsWidget.svelte'),
    filetypes: () => import('../home/FileTypesWidget.svelte'),
    upload: () => import('../home/UploadWidget.svelte'),
    ai: () => import('../home/AiWidget.svelte'),
  }
  const loaded = $state<Partial<Record<WidgetId, Component<any>>>>({})
  const visible = $derived(home.visible)
  $effect(() => {
    // Texts of the components are not in the core dictionary (tools/i18n-split.mjs MODERN_LAZY) → wait for the full language file
    for (const id of visible) if (!loaded[id]) Promise.all([LOAD[id](), fullLocale()]).then(([m]) => (loaded[id] = m.default))
  })
  let customizing = $state(false)
  // Load panel and bars only on demand (budget first call)
  let ui = $state.raw<{ Panel: Component<any>; Bar: Component<any> } | null>(null)
  $effect(() => {
    if (customizing && !ui)
      Promise.all([import('../home/CustomizePanel.svelte'), import('../home/WidgetBar.svelte'), fullLocale()]).then(([p, b]) => (ui = { Panel: p.default, Bar: b.default }))
  })
  const editing = $derived(customizing && !!ui)

  let status = $state('')
  let drag = $state<WidgetId | null>(null)
  let over = $state<{ id: WidgetId; after: boolean } | null>(null)
  let grid = $state<HTMLElement>()

  async function save(next: WidgetEntry[] | null) {
    try {
      await home.save(next)
      status = t('m.home.saved')
    } catch (e) {
      status = ''
      toastService.showError(t('common.could_not_save'), e)
    }
  }
  /** One place up/down among the visible components; focus stays on the component */
  async function move(id: WidgetId, delta: number) {
    const target = visible[visible.indexOf(id) + delta]
    if (!target) return
    await save(moveWidgetBeside(home.list, id, target, delta > 0))
    await tick()
    const bar = grid?.querySelector<HTMLElement>(`[data-w="${id}"]`)
    bar?.querySelector<HTMLElement>(`.${delta < 0 ? 'up' : 'down'}:not([disabled])`)?.focus()
    if (!bar?.contains(document.activeElement)) bar?.querySelector<HTMLElement>('button:not([disabled])')?.focus()
    bar?.scrollIntoView({ block: 'nearest' })
  }
  async function hide(id: WidgetId) {
    await save(toggleWidget(home.list, id, false))
    await tick()
    document.getElementById('d2-hc-' + id)?.focus()
  }
  /** On the whole page area, not only on the components: empty space takes the drop as well */
  function ondragover(e: DragEvent) {
    if (!drag || !grid) return
    e.preventDefault()
    if (e.dataTransfer) e.dataTransfer.dropEffect = 'move'
    const boxes = [...grid.querySelectorAll<HTMLElement>('[data-w]')].map((el) => {
      const { left, right, top, bottom } = el.getBoundingClientRect()
      return { id: el.dataset.w as WidgetId, left, right, top, bottom }
    })
    const next = dropTarget(boxes, e.clientX, e.clientY, grid.clientWidth)
    if (over?.id !== next?.id || over?.after !== next?.after) over = next
  }
  function ondragleave(e: DragEvent) {
    if (!(e.currentTarget as HTMLElement).contains(e.relatedTarget as Node | null)) over = null
  }
  function ondrop(e: DragEvent) {
    if (!drag) return
    e.preventDefault()
    const next = over && moveWidgetBeside(home.list, drag, over.id, over.after)
    if (next && next.some((w, i) => w.id !== home.list[i].id)) save(next)
    drag = over = null
  }
  function onkeydown(e: KeyboardEvent, id: WidgetId) {
    if (!editing || !e.altKey || (e.key !== 'ArrowUp' && e.key !== 'ArrowDown')) return
    e.preventDefault()
    move(id, e.key === 'ArrowUp' ? -1 : 1)
  }
  function onescape(e: KeyboardEvent) {
    if (!customizing || e.key !== 'Escape' || e.defaultPrevented || document.querySelector('[role="dialog"]')) return
    e.preventDefault()
    customizing = false
  }
</script>

<svelte:window onkeydown={onescape} />

<div class="ov" id="d2-home">
  <header class="d2-pane-head head">
    <h1>{t('common.dashboard')}</h1>
    <span class="grow"></span>
    <button class="d2-btn sm" id="d2-home-customize" aria-expanded={customizing} onclick={() => (customizing = !customizing)}><Icon name="pencil" />{t('m.home.customize')}</button>
  </header>

  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div class="body d2-scroll" {ondragover} {ondragleave} {ondrop}>
    {#if visible.length === 0}
      <div class="d2-empty">
        <Icon name="grid-1x2" size="2.5rem" />
        <p>{t('m.home.no_widgets')}</p>
        <button class="d2-btn" onclick={() => (customizing = true)}><Icon name="pencil" />{t('m.home.customize')}</button>
      </div>
    {:else}
      <div class="grid" bind:this={grid}>
        {#each visible as id, i (id)}
          <!-- Dragging is only a shortcut; keyboard: buttons of the bar or Alt+arrow -->
          <!-- svelte-ignore a11y_no_static_element_interactions -->
          <div
            class="cell"
            class:wide={WIDE.includes(id)}
            class:editing
            class:dragged={drag === id}
            class:before={over?.id === id && !over.after && drag !== id}
            class:after={over?.id === id && over.after && drag !== id}
            data-w={id}
            draggable={editing}
            ondragstart={(e) => {
              drag = id
              e.dataTransfer?.setData('text/plain', id)
              if (e.dataTransfer) e.dataTransfer.effectAllowed = 'move'
            }}
            ondragend={() => (drag = over = null)}
            onkeydown={(e) => onkeydown(e, id)}
          >
            {#if editing && ui}
              {@const Bar = ui.Bar}
              <Bar {id} first={i === 0} last={i === visible.length - 1} onmove={(d: number) => move(id, d)} onhide={() => hide(id)} chart={id === 'filetypes' ? chartOf(home.list, id) : undefined} onchart={(c: ChartKind) => save(setChart(home.list, id, c))} />
            {/if}
            <div class="content" inert={editing}>
              {#if loaded[id]}
                {@const W = loaded[id]}
                {#if id === 'filetypes'}<W chart={chartOf(home.list, id)} />{:else}<W />{/if}
              {:else}
                <div class="ph d2-muted" aria-busy="true">{t('common.loading')}</div>
              {/if}
            </div>
          </div>
        {/each}
      </div>
    {/if}
  </div>

  {#if editing && ui}
    {@const Panel = ui.Panel}
    <Panel list={home.list} aiOn={home.aiOn} {status} onsave={save} onclose={() => (customizing = false)} />
  {/if}
</div>

<style>
  .ov {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: var(--d2-bg);
  }
  .head {
    background: var(--d2-surface);
    flex-wrap: wrap;
  }
  .grow {
    flex: 1;
  }
  .body {
    flex: 1;
    min-height: 0;
    overflow: auto;
    padding: var(--d2-s3) var(--d2-s4) var(--d2-s4);
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(100%, 340px), 1fr));
    gap: var(--d2-s3);
    align-items: stretch;
  }
  .cell {
    min-width: 0;
  }
  .content {
    height: 100%;
  }
  .cell.editing {
    position: relative;
    display: flex;
    flex-direction: column;
    gap: var(--d2-s1);
    padding: var(--d2-s1);
    border: 1px dashed var(--d2-border-strong);
    border-radius: var(--d2-r2);
    cursor: grab;
  }
  .cell.editing .content {
    flex: 1;
    height: auto;
    min-height: 0;
  }
  .cell.dragged {
    opacity: 0.4;
  }
  .cell.before,
  .cell.after {
    border-color: var(--d2-accent);
  }
  .cell.before {
    box-shadow: -4px 0 0 var(--d2-accent);
  }
  .cell.after {
    box-shadow: 4px 0 0 var(--d2-accent);
  }
  .cell.wide.before {
    box-shadow: 0 -4px 0 var(--d2-accent);
  }
  .cell.wide.after {
    box-shadow: 0 4px 0 var(--d2-accent);
  }
  .cell.wide {
    grid-column: 1 / -1;
  }
  .ph {
    padding: var(--d2-s4);
    border: 1px solid var(--d2-border);
    border-radius: var(--d2-r2);
    background: var(--d2-surface);
  }
  @media (max-width: 767.98px) {
    .body {
      padding: var(--d2-s2);
    }
    .cell.before {
      box-shadow: 0 -4px 0 var(--d2-accent);
    }
    .cell.after {
      box-shadow: 0 4px 0 var(--d2-accent);
    }
  }
</style>
