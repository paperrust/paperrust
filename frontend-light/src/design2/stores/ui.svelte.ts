// UI state of the frame (palette, help, mobile navigation, sidebar rail, theme).
import { session, SETTINGS_KEYS } from '../../stores/settings.svelte'
import { clampNavWidth, isRail, readGroupOpen, readNavCollapsed, readNavFit, readNavWidth, writeGroupOpen, writeNavCollapsed, writeNavFit, writeNavWidth } from '../lib/navrail'
import { NAV_GROUPS } from '../lib/nav-sections'
import { t } from '../../lib/i18n'
import { applyColors, applyDensity, applyTheme, COLOR_SETS, COLORS_KEY, colorsOf, densityOf, DENSITY_KEY, nextTheme, rememberLook, themeMode, type ColorSet, type Density, type ThemeMode } from '../lib/theme'

class UiState {
  paletteOpen = $state(false)
  paletteQuery = $state('')
  helpOpen = $state(false)
  uploadOpen = $state(false)
  /** files are being dragged over the window (DropZone) */
  filesOver = $state(false)
  navOpen = $state(false)
  /** < 768 px: panes as stack/tabs */
  mobile = $state(typeof matchMedia !== 'undefined' && matchMedia('(max-width: 767.98px)').matches)
  /** < 1100 px: sidebar as icon bar */
  compact = $state(typeof matchMedia !== 'undefined' && matchMedia('(max-width: 1099.98px)').matches)
  /** < 960 px: no room for three panes side by side (folder tree, list, document) */
  narrow = $state(typeof matchMedia !== 'undefined' && matchMedia('(max-width: 959.98px)').matches)
  /** sidebar collapsed to the icon rail by the user (stored per browser) */
  navCollapsed = $state(readNavCollapsed())
  /** tablet width: sidebar opened with labels for now (not stored) */
  compactOpen = $state(false)
  /** sidebar shown as icon rail (tablet width or collapsed by the user; not on the phone) */
  get rail() {
    return isRail(this.mobile, this.compact, this.navCollapsed, this.compactOpen)
  }
  /** width of the sidebar in px, dragged by the user (null = not) or fitted to the labels (both stored per browser) */
  private navOwn = $state(readNavWidth())
  private navFit = $state(readNavFit())
  get navWidth() {
    return this.navOwn ?? this.navFit
  }
  /** opened groups of the sidebar by id (stored per browser) */
  openGroups = $state<Record<string, boolean>>(Object.fromEntries(NAV_GROUPS.map((g) => [g.id, readGroupOpen(g.id)])))
  theme = $state<ThemeMode>('auto')
  density = $state<Density>('normal')
  colors = $state<ColorSet>(COLOR_SETS[0])

  constructor() {
    if (typeof matchMedia === 'undefined') return
    const m = matchMedia('(max-width: 767.98px)')
    m.addEventListener('change', (e) => (this.mobile = e.matches))
    const n = matchMedia('(max-width: 959.98px)')
    n.addEventListener('change', (e) => (this.narrow = e.matches))
    const c = matchMedia('(max-width: 1099.98px)')
    c.addEventListener('change', (e) => (this.compact = e.matches))
  }

  syncTheme() {
    this.theme = themeMode(session.get(SETTINGS_KEYS.DARK_MODE_USE_SYSTEM), session.get(SETTINGS_KEYS.DARK_MODE_ENABLED))
    this.density = densityOf(session.settings)
    applyDensity(this.density)
    this.colors = colorsOf(session.settings)
    applyColors(this.colors)
    rememberLook(this.theme, this.colors)
  }

  /** Set density (compact/normal) and store in ui_settings */
  async setDensity(d: Density) {
    this.density = d
    applyDensity(d)
    const { setSetting, storeSettings } = await import('../../stores/settingsSave.svelte')
    setSetting(DENSITY_KEY, d)
    return storeSettings()
  }

  /** Set the colors of sidebar, top bar and pages and store in ui_settings; the previous ones return if that fails */
  async setColors(c: ColorSet) {
    const before = this.colors
    const show = (x: ColorSet) => {
      this.colors = x
      applyColors(x)
      rememberLook(this.theme, x)
    }
    show(c)
    const { setSetting, storeSettings } = await import('../../stores/settingsSave.svelte')
    setSetting(COLORS_KEY, c)
    try {
      await storeSettings()
    } catch (e) {
      // a newer choice stays
      if (this.colors === c) {
        setSetting(COLORS_KEY, before)
        show(before)
      }
      throw e
    }
  }

  /** Set theme and store in ui_settings (like the classic UI) */
  async setTheme(mode: ThemeMode) {
    this.theme = mode
    applyTheme(mode)
    rememberLook(mode, this.colors)
    const { setSetting, storeSettings } = await import('../../stores/settingsSave.svelte')
    setSetting(SETTINGS_KEYS.DARK_MODE_USE_SYSTEM, mode === 'auto')
    setSetting(SETTINGS_KEYS.DARK_MODE_ENABLED, mode === 'dark')
    storeSettings().catch(() => {})
  }

  get themeIcon(): string {
    return this.theme === 'dark' ? 'moon' : this.theme === 'light' ? 'sun' : 'circle-half'
  }
  get themeLabel(): string {
    return `${t('common.appearance')}: ${this.theme === 'light' ? t('common.light') : this.theme === 'dark' ? t('common.dark') : t('common.system')}`
  }

  cycleTheme() {
    return this.setTheme(nextTheme(this.theme))
  }

  toggleNav() {
    if (this.compact) {
      this.compactOpen = !this.compactOpen
      return
    }
    this.navCollapsed = !this.navCollapsed
    writeNavCollapsed(this.navCollapsed)
  }

  /** null = fit to the labels again; store = false while dragging */
  setNavWidth(w: number | null, store = true) {
    this.navOwn = w === null ? null : clampNavWidth(w)
    if (store) writeNavWidth(this.navOwn)
  }

  fitNav(w: number) {
    if (w === this.navFit) return
    this.navFit = w
    writeNavFit(w)
  }

  toggleGroup(id: string) {
    this.openGroups[id] = !this.openGroups[id]
    writeGroupOpen(id, this.openGroups[id])
  }

  openPalette(q = '') {
    this.paletteQuery = q
    this.paletteOpen = true
  }
}

export const ui = new UiState()
