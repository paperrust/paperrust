<!-- Pages of the sidebar groups Attributes, Organize and System (lib/nav-sections.ts): the existing component of the
     classic Light UI (same routes, same logic and dialogs) or an own component of the PaperRust design
     (design2/admin/*, design2/settings/ai). No area list of its own, the sidebar is the only one. Dialogs appear as a side sheet
     (classic.css). Visibility: sections.ts. -->
<script lang="ts">
  import 'bootstrap/dist/css/bootstrap.css'
  import '../../styles/global.scss'
  import './classic.css'
  import { setContext, tick, type Component } from 'svelte'
  import { t, msg } from '../../lib/i18n'
  import { router } from '../../router.svelte'
  import { session } from '../../stores/settings.svelte'
  import ModalHost from '../../components/common/confirm-dialog/ModalHost.svelte'
  import { PAGE_BAR, PageBarSlot } from '../../lib/page-bar.svelte'
  import PageBar from '../components/PageBar.svelte'
  import { ui } from '../stores/ui.svelte'
  import { sections } from '../stores/sections.svelte'
  import { SECTION_DEFS } from '../lib/nav-sections'
  import { allowedSections, sectionFor, visibleSections } from './sections'

  type Mod = { default: Component<any> }
  type Loader = () => Promise<Mod>

  // Own components of the PaperRust design (design2/admin/)
  const usersAdmin: Loader = () => import('../admin/UsersAdmin.svelte')
  const rolesAdmin: Loader = () => import('../admin/RolesAdmin.svelte')
  const aiSettings: Loader = () => import('../settings/ai/AiSettings.svelte')

  interface View {
    /** Key in the cache and for the host tag */
    host: string
    load: Loader
    /** own component of the PaperRust design (without classic host/Bootstrap frame) */
    native?: boolean
  }
  const attrs: View = { host: 'document-attributes', load: () => import('../../components/manage/document-attributes/DocumentAttributes.svelte') }
  const v = (host: string, load: Loader, native = false) => () => ({ host, load, native })
  /** Page per section (path in lib/nav-sections.ts) */
  const VIEWS: Record<string, (path: string) => View> = {
    'attributes/tags': () => attrs,
    'attributes/correspondents': () => attrs,
    'attributes/documenttypes': () => attrs,
    'attributes/storagepaths': () => attrs,
    'attributes/customfields': () => attrs,
    savedviews: v('saved-views', () => import('../../components/manage/saved-views/SavedViews.svelte')),
    'share-links': v('share-links', () => import('../../components/manage/share-links/ShareLinks.svelte')),
    'tools/asn': v('asn-labels', () => import('../../components/tools/asn-labels/AsnLabels.svelte')),
    'tools/scan': v('scan', () => import('../../components/tools/scan/Scan.svelte')),
    trash: v('trash', () => import('../../components/admin/trash/Trash.svelte')),
    usersgroups: v('users-admin', usersAdmin, true),
    roles: v('roles-admin', rolesAdmin, true),
    mail: v('mail', () => import('../../components/manage/mail/Mail.svelte')),
    'tools/scanners': v('scanners', () => import('../../components/tools/scanners/Scanners.svelte')),
    protection: v('protection', () => import('../../components/tools/protection/Protection.svelte')),
    tasks: v('tasks', () => import('../../components/admin/tasks/Tasks.svelte')),
    logs: v('logs', () => import('../../components/admin/logs/Logs.svelte')),
    ai: v('ai-settings', aiSettings, true),
    config: (p) =>
      /^settings\/system(\/|$)/.test(p)
        ? { host: 'settings-system', load: () => import('../../components/admin/settings/system/System.svelte') }
        : { host: 'config', load: () => import('../../components/admin/config/Config.svelte') },
  }

  sections.load()
  const visible = $derived(visibleSections(SECTION_DEFS, sections.viewer))
  /** allowed as a route (e.g. roles also in classic mode) */
  const allowed = $derived(allowedSections(SECTION_DEFS, sections.viewer))
  const current = $derived(sectionFor(allowed, router.path))
  const view = $derived(current ? (VIEWS[current.path]?.(router.path) ?? null) : null)
  /** Route belongs here, but is not allowed → first allowed page */
  const denied = $derived(!current && sections.rolesKnown && !!session.data && sectionFor(SECTION_DEFS, router.path) !== undefined)
  $effect(() => {
    if (denied && visible.length) router.navigate((visible.find((s) => s.area === 'order' || s.area === 'system') ?? visible[0]).path, true)
  })

  // Title bar: the classic components hand over title and actions (PageHeader). Own components bring their own bar;
  // until a page is loaded its name from the sidebar stands there, so that nothing jumps.
  const bar = new PageBarSlot()
  setContext(PAGE_BAR, bar)
  const title = $derived(current?.path === 'config' ? t('common.configuration') : bar.content?.title || (current ? t(current.label) : ''))
  /** The classic text names all five lists at once; next to the name of one list it says nothing about that list */
  const ABOUT: Record<string, string> = {
    'attributes/tags': msg('m.manage.about_tags'),
    'attributes/correspondents': msg('m.manage.about_correspondents'),
    'attributes/documenttypes': msg('m.manage.about_document_types'),
    'attributes/storagepaths': msg('m.manage.about_storage_paths'),
    'attributes/customfields': msg('m.manage.about_custom_fields'),
  }
  const about = $derived(current && ABOUT[current.path])

  const cache = $state<Record<string, Component<any>>>({})
  $effect(() => {
    const w = view
    if (w && !cache[w.host]) w.load().then((m) => (cache[w.host] = m.default))
  })
  // phone: the attribute tabs scroll sideways, the chosen one is always in sight
  $effect(() => {
    void router.path
    if (!ui.mobile || !(view && cache[view.host])) return
    void tick().then(() => document.querySelector('#d2-classic-pane .nav-underline .active')?.scrollIntoView({ block: 'nearest', inline: 'nearest' }))
  })
  const configTabs = [
    { path: 'config', label: msg('m.manage.config_app') },
    { path: 'settings/system', label: msg('m.manage.config_server') },
  ]
  const configActive = $derived(/^settings\/system(\/|$)/.test(router.path) ? 'settings/system' : 'config')
</script>

<div class="mh">
  {#if current && !(view?.native && cache[view.host])}
    <PageBar {title} subtitle={bar.content?.subTitle} info={about ? t(about) : bar.content?.info} infoLink={bar.content?.infoLink} loading={bar.content?.loading} children={bar.content?.children} />
  {/if}
  {#if current?.path === 'config'}
    <div class="subtabs" role="tablist" aria-label={t('common.configuration')}>
      {#each configTabs as c (c.path)}
        <a role="tab" href={router.href(c.path)} aria-selected={configActive === c.path} class:on={configActive === c.path}>{t(c.label)}</a>
      {/each}
    </div>
  {/if}
  <div class="d2-scroll pane" class:d2-classic={!view?.native} class:notabs={!ui.rail && !ui.mobile && ui.openGroups.attributes} id="d2-classic-pane">
    {#if !visible.length && !current && session.data}
      <p class="d2-muted">{t('m.manage.no_sections')}</p>
    {:else if current && !view}
      <p class="d2-muted" id="d2-manage-unavailable">{t('m.manage.not_available_yet')}</p>
    {:else if view && cache[view.host]}
      {@const C = cache[view.host]}
      {#if view.native}<C />
      {:else if view.host === 'document-attributes'}<pngx-document-attributes sh-document-attributes=""><C /></pngx-document-attributes>
      {:else if view.host === 'saved-views'}<pngx-saved-views sh-saved-views=""><C /></pngx-saved-views>
      {:else if view.host === 'workflows'}<pngx-workflows sh-workflows=""><C /></pngx-workflows>
      {:else if view.host === 'mail'}<pngx-mail sh-mail=""><C /></pngx-mail>
      {:else if view.host === 'asn-labels'}<pngx-asn-labels sh-asn-labels=""><C /></pngx-asn-labels>
      {:else if view.host === 'users-groups'}<pngx-users-groups sh-users-groups=""><C /></pngx-users-groups>
      {:else if view.host === 'tasks'}<pngx-tasks sh-tasks=""><C /></pngx-tasks>
      {:else if view.host === 'logs'}<pngx-logs sh-logs=""><C /></pngx-logs>
      {:else if view.host === 'trash'}<pngx-trash sh-trash=""><C /></pngx-trash>
      {:else if view.host === 'config'}<pngx-config sh-config=""><C /></pngx-config>
      {:else if view.host === 'settings-system'}<pngx-settings-system sh-settings-system=""><C /></pngx-settings-system>
      {:else if view.host === 'share-links'}<pngx-share-links sh-share-links=""><C /></pngx-share-links>
      {:else if view.host === 'scan'}<pngx-scan sh-scan=""><C /></pngx-scan>
      {:else if view.host === 'scanners'}<pngx-scanners sh-scanners=""><C /></pngx-scanners>
      {:else if view.host === 'protection'}<pngx-protection sh-protection=""><C /></pngx-protection>
      {/if}
    {:else}
      <p class="d2-muted" aria-busy="true">{t('common.loading')}</p>
    {/if}
  </div>
</div>
<ModalHost />

<style>
  .mh {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }
  .pane {
    flex: 1;
  }
  /* The sidebar already shows the attribute lists: no second set of tabs */
  .notabs :global(pngx-document-attributes > .nav-underline) {
    display: none;
  }
  .pane:not(.d2-classic) {
    background: var(--d2-surface);
  }
  /* Sub-tabs of the configuration (Application · Server) */
  .subtabs {
    display: flex;
    gap: 2px;
    flex: none;
    padding: 0 var(--d2-s2);
    border-bottom: 1px solid var(--d2-border);
    background: var(--d2-surface);
  }
  .subtabs a {
    position: relative;
    display: flex;
    align-items: center;
    height: 40px;
    padding: 0 var(--d2-s3);
    color: var(--d2-text-2);
    font-weight: 500;
    text-decoration: none;
  }
  .subtabs a.on {
    color: var(--d2-text);
    font-weight: 600;
  }
  .subtabs a.on::after {
    content: '';
    position: absolute;
    left: 8px;
    right: 8px;
    bottom: -1px;
    height: 2px;
    background: var(--d2-accent);
  }
  /* Server settings: the classic component's own tab bar duplicates the sub-tabs */
  .pane :global(pngx-settings-system > .nav-tabs) {
    display: none;
  }
</style>
