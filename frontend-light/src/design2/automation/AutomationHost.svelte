<!-- "Automation" area (topic 10 B, docs/WORKFLOWS-NEU.md): workflows, email fetching, AI review list (only with AI).
     Routes: automation[/workflows], automation/workflows/new|:id, automation/mail, automation/mail/new|:id,
     automation/review. Each part appears only with the matching permission (lib/nav-sections.ts); switching between them: sidebar. -->
<script lang="ts">
  import './automation.css'
  import { onMount, type Component } from 'svelte'
  import { t } from '../../lib/i18n'
  import { router } from '../../router.svelte'
  import { session } from '../../stores/settings.svelte'
  import { aiStatus } from '../ai/status.svelte'
  import { SECTION_DEFS } from '../lib/nav-sections'
  import { visibleSections } from '../manage/sections'
  import { sections } from '../stores/sections.svelte'
  import { auto } from './store.svelte'

  type Part = 'workflows' | 'mail' | 'review'
  const parts = $derived(visibleSections(SECTION_DEFS, sections.viewer).filter((s) => s.area === 'automation'))

  /** Route → part + subpage */
  const route = $derived.by(() => {
    const p = router.path.split('/')
    const k = (p[1] ?? 'workflows') as Part
    return { part: (['workflows', 'mail', 'review'].includes(k) ? k : 'workflows') as Part, id: p[2] ?? null }
  })
  const allowed = $derived(parts.some((x) => x.path === 'automation/' + route.part))
  /** AI status queried (before that the review list is not decided yet) */
  let aiChecked = $state(!!aiStatus.data)
  $effect(() => {
    // part not allowed → first allowed one (e.g. review list with AI off)
    if (!allowed && parts.length && (route.part !== 'review' || aiChecked)) router.navigate(parts[0].path, true)
  })

  type Loader = () => Promise<{ default: Component<any> }>
  const VIEWS: Record<string, Loader> = {
    list: () => import('./WorkflowList.svelte'),
    editor: () => import('./WorkflowEditor.svelte'),
    mail: () => import('./MailFlows.svelte'),
    mailEditor: () => import('./MailFlowEditor.svelte'),
    review: () => import('../ai/ReviewList.svelte'),
  }
  const viewKey = $derived(route.part === 'review' ? 'review' : route.part === 'mail' ? (route.id ? 'mailEditor' : 'mail') : route.id ? 'editor' : 'list')
  const cache = $state<Record<string, Component<any>>>({})
  $effect(() => {
    const k = viewKey
    if (!cache[k]) VIEWS[k]().then((m) => (cache[k] = m.default))
  })

  onMount(() => {
    void auto.load()
    if (!aiStatus.data) void aiStatus.refresh().finally(() => (aiChecked = true))
  })
</script>

<div class="au-host">
  <div class="au-pane">
    {#if !parts.length && session.data}
      <p class="d2-muted au-pad">{t('m.auto.no_access')}</p>
    {:else if cache[viewKey] && allowed}
      {@const C = cache[viewKey]}
      {#key viewKey === 'editor' || viewKey === 'mailEditor' ? `${viewKey}-${route.id}` : viewKey}
        <C id={route.id} />
      {/key}
    {:else}
      <p class="d2-muted au-pad" aria-busy="true">{t('common.loading')}</p>
    {/if}
  </div>
</div>
