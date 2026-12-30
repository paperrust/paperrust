<!-- User menu at the bottom of the sidebar: avatar with name (icon bar: avatar only). On the phone, where the top
     bar has no room for them, it also holds light/dark, documentation and tour; the tour also if its button is hidden. -->
<script lang="ts">
  import { withPrefix } from '../../lib/script-prefix'
  import { clearAccountStorage } from '../../stores/account-storage'
  import { t } from '../../lib/i18n'
  import { isLocalDesktopWindow } from '../../lib/desktop-local'
  import { session } from '../../stores/settings.svelte'
  import { router } from '../../router.svelte'
  import { ui } from '../stores/ui.svelte'
  import { tourButtonOf } from '../lib/theme'
  import Icon from './Icon.svelte'
  import NewTab from './NewTab.svelte'
  import Menu from './Menu.svelte'

  let open = $state(false)
  // Desktop app, local window: no "Log out" (automatic login, docs/DESKTOP.md §25)
  const localDesktop = isLocalDesktopWindow()
  const tourHere = $derived(ui.mobile || !tourButtonOf(session.settings))

  async function switchClassic() {
    const m = await import('../../lib/design-apply')
    await m.applyDesign('classic')
  }
</script>

<div class="pop">
  <button class="d2-btn ghost user" type="button" id="d2-user" aria-label={t('common.user_menu')} title={ui.rail ? session.displayName : undefined} aria-expanded={open} onclick={() => (open = !open)}>
    <span class="avatar" aria-hidden="true">{(session.displayName || '?').slice(0, 1).toUpperCase()}</span>
    {#if !ui.rail}<span class="name">{session.displayName}</span>{/if}
  </button>
  {#if open}
    <Menu onclose={() => (open = false)} label={t('common.user_menu')} align="left">
      <div class="d2-menu-label">{t('common.logged_in', { INTERPOLATION: session.displayName })}</div>
      <a class="d2-menu-item" href={router.href('settings/account')} onclick={() => (open = false)}><Icon name="person-circle" />{t('frame.my_profile')}</a>
      {#if ui.mobile}
        <button class="d2-menu-item" id="d2-theme" onclick={() => ui.cycleTheme()}><Icon name={ui.themeIcon} />{ui.themeLabel}</button>
      {/if}
      <button class="d2-menu-item" onclick={() => { open = false; ui.helpOpen = true }}><Icon name="keyboard" />{t('common.keyboard_shortcuts')}</button>
      {#if ui.mobile}
        <a class="d2-menu-item" href={withPrefix('/rs/docs/README.md')} target="_blank" rel="noopener" onclick={() => (open = false)}><Icon name="question-circle" />{t('common.documentation')}<NewTab /></a>
      {/if}
      {#if tourHere}
        <button class="d2-menu-item" id="d2-start-tour" onclick={() => { open = false; ui.navOpen = false; dispatchEvent(new Event('pr:start-tour')) }}><Icon name="signpost" />{t('m.tour.start')}</button>
      {/if}
      <button class="d2-menu-item" id="d2-switch-classic" onclick={switchClassic}><Icon name="layout-three-columns" />{t('m.ui.switch_classic_interface')}</button>
      <a class="d2-menu-item" id="d2-about" href={router.href('settings/about')} onclick={() => (open = false)}><Icon name="info-circle" />{t('m.settings.about')}</a>
      {#if !localDesktop}
        <div class="d2-menu-sep"></div>
        <a class="d2-menu-item" href={withPrefix('/accounts/logout/')} onclick={() => clearAccountStorage()}><Icon name="door-open" />{t('common.logout')}</a>
      {/if}
    </Menu>
  {/if}
</div>

<style>
  .pop {
    flex: 1;
    min-width: 0;
  }
  .user {
    width: 100%;
    height: 36px;
    justify-content: flex-start;
    padding: 0 var(--d2-s2);
  }
  :global(.rail) .user {
    justify-content: center;
  }
  .avatar {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex: none;
    width: 26px;
    height: 26px;
    border-radius: 50%;
    background: var(--d2-frame-hover);
    color: var(--d2-text);
    font-weight: 700;
    font-size: var(--d2-fs-sm);
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
  }
</style>
