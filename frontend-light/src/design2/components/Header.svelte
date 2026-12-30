<!-- Top bar, one surface with the sidebar: logo above the sidebar, collapse button where both meet,
     search/command palette (Ctrl+K; with AI on also "Ask question"), upload (opens UploadDialog), light/dark/system,
     tour (can be hidden in the settings), documentation,
     bell (background jobs and messages).
     The user menu is at the bottom of the sidebar (UserMenu.svelte). -->
<script lang="ts">
  import type { Component } from 'svelte'
  import { withPrefix } from '../../lib/script-prefix'
  import { fullLocale, t } from '../../lib/i18n'
  import { session, SETTINGS_KEYS } from '../../stores/settings.svelte'
  import { toastService } from '../../stores/toasts.svelte'
  import { consumerStatus } from '../../stores/uploads.svelte'
  import { router } from '../../router.svelte'
  import { ui } from '../stores/ui.svelte'
  import { tourButtonOf } from '../lib/theme'
  import { jobs } from '../stores/jobs.svelte'
  import Icon from './Icon.svelte'
  import Pip from './Pip.svelte'

  let bellOpen = $state(false)
  const unread = $derived(toastService.toasts.filter((x) => !x.read).length)
  const busy = $derived(consumerStatus.getConsumerStatusNotCompleted().length)
  const isMac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform)
  const aiOn = $derived(!!session.get(SETTINGS_KEYS.AI_ENABLED))
  const tourButton = $derived(tourButtonOf(session.settings))
  const navLabel = $derived(ui.rail ? t('m.ui.expand_sidebar') : t('m.ui.collapse_sidebar'))

  // One bell for background jobs (status pips) and messages (number); the panel is loaded on first use
  const canJobs = $derived(session.can('view', 'paperlesstask'))
  const pips = $derived(canJobs ? jobs.pips : [])
  let BellMenu = $state<Component<{ onclose: () => void; showJobs: boolean }> | null>(null)
  const bellLabel = $derived.by(() => {
    const parts = !canJobs ? [] : jobs.failed ? [t('m.jobs.load_failed')] : [jobs.active.length ? `${t('admin.tasks.in_progress')}: ${jobs.active.length}` : '', jobs.failureCount ? `${t('dialog.share_bundle.status_failed')}: ${jobs.failureCount}` : '']
    const all = [...parts, unread ? `${t('m.bell.messages')}: ${unread}` : ''].filter(Boolean)
    return [canJobs ? t('m.bell.title') : t('m.bell.messages'), all.join(', ')].filter(Boolean).join(' – ')
  })
  $effect(() => {
    if (canJobs) return jobs.start()
  })
  $effect(() => {
    void busy // an upload was handed over or finished
    jobs.poke()
  })
  async function toggleBell() {
    bellOpen = !bellOpen
    if (bellOpen && !BellMenu) BellMenu = (await Promise.all([import('./BellMenu.svelte'), fullLocale()]))[0].default
  }

  const docsLabel = `${t('common.documentation')} (${t('m.ui.new_tab')})`
</script>

<header class="hdr d2-frame">
  {#if ui.mobile}
    <button class="d2-btn ghost icon" aria-label={t('m.ui.open_navigation')} title={t('m.ui.open_navigation')} aria-expanded={ui.navOpen} onclick={() => (ui.navOpen = !ui.navOpen)}><Icon name="list" size="1.25rem" /></button>
  {/if}
  <a class="brand" href={router.href('dashboard')} aria-label={t('m.ui.paperrust_overview')}>
    <svg viewBox="0 0 120 140" aria-hidden="true">
      <path d="M24 12 H80 L104 36 V122 Q104 128 98 128 H30 Q24 128 24 122 V18 Q24 12 30 12 Z" fill="none" stroke="currentColor" stroke-width="9" stroke-linejoin="round" />
      <path d="M80 12 V30 Q80 36 86 36 H104 Z" fill="currentColor" stroke="currentColor" stroke-width="7" stroke-linejoin="round" />
      <rect x="38" y="56" width="50" height="9" rx="4.5" fill="currentColor" />
      <rect x="38" y="76" width="38" height="9" rx="4.5" fill="currentColor" />
      <rect x="38" y="96" width="46" height="9" rx="4.5" fill="currentColor" />
    </svg>
    {#if !ui.mobile && !ui.rail}<span>PaperRust</span>{/if}
  </a>
  {#if !ui.mobile}
    <button class="d2-btn ghost icon" type="button" id="d2-nav-toggle" aria-expanded={!ui.rail} aria-controls="d2-nav" aria-label={navLabel} title={navLabel} onclick={() => ui.toggleNav()}><Icon name="layout-sidebar" size="1.125rem" /></button>
  {/if}

  <button class="search" id="d2-search" onclick={() => ui.openPalette()} aria-keyshortcuts="Control+K" aria-label={t('m.ui.search_run_command')}>
    <Icon name="search" />
    <span class="ph">{ui.mobile ? t('common.search') : aiOn ? t('m.ui.search_documents_commands_ask') : t('m.ui.search_documents_commands')}</span>
    {#if !ui.mobile}<span class="d2-kbd">{isMac ? '⌘' : 'Ctrl'}</span><span class="d2-kbd">K</span>{/if}
  </button>

  <div class="actions">
    <button class="d2-btn primary" id="d2-upload" onclick={() => (ui.uploadOpen = true)} aria-haspopup="dialog" aria-keyshortcuts="u" title={consumerStatus.folder ? t('m.folders.upload_into', { PH: consumerStatus.folder.name }) : undefined}>
      <Icon name="cloud-arrow-up" />{#if !ui.mobile}<span>{t('common.upload')}</span>{/if}
      {#if busy}<span class="d2-badge" aria-label={t('m.ui.in_progress', { PH: busy })}>{busy}</span>{/if}
    </button>

    {#if !ui.mobile}
      <button class="d2-btn ghost icon" type="button" id="d2-theme" aria-label={ui.themeLabel} title={ui.themeLabel} onclick={() => ui.cycleTheme()}><Icon name={ui.themeIcon} size="1.125rem" /></button>
      {#if tourButton}
        <button class="d2-btn ghost icon" type="button" id="d2-tour-button" aria-label={t('m.tour.start')} title={t('m.tour.start')} onclick={() => dispatchEvent(new Event('pr:start-tour'))}><Icon name="signpost" size="1.125rem" /></button>
      {/if}
      <a class="d2-btn ghost icon" id="d2-docs" href={withPrefix('/rs/docs/README.md')} target="_blank" rel="noopener" aria-label={docsLabel} title={docsLabel}><Icon name="question-circle" size="1.125rem" /></a>
    {/if}

    <div class="pop">
      <button class="d2-btn ghost icon" type="button" id="d2-bell" aria-haspopup="menu" aria-expanded={bellOpen} aria-label={bellLabel} title={bellLabel} onclick={toggleBell}>
        <Icon name="bell" size="1.125rem" />
        {#if pips.length}<span class="pips">{#each pips as s (s)}<span class="pip"><Pip state={s} /></span>{/each}</span>{/if}
        {#if unread}<span class="dot" aria-hidden="true">{unread > 99 ? '99+' : unread}</span>{/if}
      </button>
      {#if bellOpen && BellMenu}<BellMenu showJobs={canJobs} onclose={() => (bellOpen = false)} />{/if}
    </div>
  </div>
</header>

<style>
  .hdr {
    display: flex;
    align-items: center;
    gap: var(--d2-s3);
    padding: 0 var(--d2-s3) 0 0;
    background: var(--d2-frame);
    min-width: 0;
    z-index: 20;
  }
  /* an open menu lies above the notifications (App.svelte) */
  .hdr:has(:global(.d2-menu)) {
    z-index: 85;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: var(--d2-s2);
    /* as wide as the sidebar: the collapse button starts where sidebar and top bar meet */
    width: calc(var(--d2-nav-w) - var(--d2-s3));
    padding-left: var(--d2-s4);
    overflow: hidden;
    flex: none;
    color: var(--d2-text);
    font-size: var(--d2-fs-lg);
    font-weight: 700;
    letter-spacing: -0.01em;
    text-decoration: none;
  }
  :global(.compact) .brand {
    justify-content: center;
    width: calc(var(--d2-rail-w) - var(--d2-s3));
    padding-left: var(--d2-s3);
  }
  :global(.mobile) .hdr {
    padding-left: var(--d2-s3);
  }
  :global(.mobile) .brand {
    width: auto;
    padding-left: 0;
  }
  .brand svg {
    width: 22px;
    height: 26px;
    flex: none;
    color: var(--d2-frame-brand);
  }
  .search {
    display: flex;
    align-items: center;
    gap: var(--d2-s2);
    flex: 1 1 auto;
    max-width: 560px;
    min-width: 0;
    height: 34px;
    padding: 0 var(--d2-s3);
    border: 1px solid var(--d2-frame-border);
    border-radius: var(--d2-r2);
    background: var(--d2-surface);
    color: var(--d2-text-3);
    cursor: text;
    text-align: left;
  }
  .search:hover {
    border-color: var(--d2-border-strong);
  }
  .ph {
    flex: 1;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .actions {
    display: flex;
    align-items: center;
    gap: var(--d2-s2);
    margin-left: auto;
    flex: none;
  }
  .pop {
    position: relative;
  }
  /* number of unread messages at the top, the pips of the jobs below the bell: neither hides the icon or the other */
  .dot {
    position: absolute;
    top: -3px;
    right: -4px;
    box-sizing: content-box;
    border: 2px solid var(--d2-frame);
    min-width: 8px;
    height: 14px;
    padding: 0 3px;
    border-radius: 9px;
    background: var(--d2-text-2);
    color: var(--d2-surface);
    font-size: 10px;
    font-weight: 700;
    line-height: 14px;
  }
  .pips {
    position: absolute;
    bottom: -5px;
    left: 50%;
    display: flex;
    transform: translateX(-50%);
  }
  /* ring in the color of the bar sets the pip off from the icon and from the other pip */
  .pip {
    border: 2px solid var(--d2-frame);
    border-radius: 50%;
    background: var(--d2-frame);
  }
</style>
