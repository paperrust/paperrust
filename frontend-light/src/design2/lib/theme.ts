// Light/dark/system for the PaperRust design. Same settings as the classic UI
// (general-settings:dark-mode:use-system / :enabled), so that both UIs match.
export type ThemeMode = 'light' | 'dark' | 'auto'

export function themeMode(useSystem: boolean, darkEnabled: boolean): ThemeMode {
  return useSystem ? 'auto' : darkEnabled ? 'dark' : 'light'
}

export function nextTheme(m: ThemeMode): ThemeMode {
  return m === 'light' ? 'dark' : m === 'dark' ? 'auto' : 'light'
}

/** data-theme (own tokens) + data-bs-theme (embedded classic components) on <html> */
export function applyTheme(mode: ThemeMode, doc: Document = document) {
  const html = doc.documentElement
  html.setAttribute('data-theme', mode)
  html.setAttribute('data-bs-theme', mode)
}

/** effectively dark? (for thumbnails, meta theme-color) */
export function isDark(mode: ThemeMode, prefersDark: boolean) {
  return mode === 'dark' || (mode === 'auto' && prefersDark)
}

// Density (docs/DESIGN2-ENTWIRREN.md §7): compact/normal, default normal. Stored per user in the
// UI settings under paperrust.density, applied as data-density on <html> (tokens.css adjusts row heights).
export type Density = 'compact' | 'normal'
export const DENSITY_KEY = 'paperrust:density'

/** Raw value from the UI settings → valid density (anything unknown = normal) */
export function densityOf(settings: Record<string, any> | null | undefined): Density {
  return settings?.paperrust?.density === 'compact' ? 'compact' : 'normal'
}

export function applyDensity(d: Density, doc: Document = document) {
  doc.documentElement.setAttribute('data-density', d)
}

// Colors of sidebar, top bar and pages (styles/colors.css), independent of light/dark. Stored per user in the UI settings
// under paperrust.colors, applied as data-colors on <html>. The first one applies to everyone who never chose.
export const COLOR_SETS = ['ink', 'sand', 'espresso', 'slate'] as const
export type ColorSet = (typeof COLOR_SETS)[number]
export const COLORS_KEY = 'paperrust:colors'

/** Raw value from the UI settings → valid color set (anything unknown = default) */
export function colorsOf(settings: Record<string, any> | null | undefined): ColorSet {
  const v = settings?.paperrust?.colors
  return COLOR_SETS.includes(v) ? v : COLOR_SETS[0]
}

export function applyColors(c: ColorSet, doc: Document = document) {
  doc.documentElement.setAttribute('data-colors', c)
}

// Last look in this browser: the settings arrive only after a request, until then the empty page already has its color.
const LOOK_KEY = 'paperrust:look'

export function rememberLook(mode: ThemeMode, colors: ColorSet) {
  try {
    localStorage.setItem(LOOK_KEY, `${mode} ${colors}`)
  } catch {
    /* no storage: the look follows with the settings */
  }
}

/** Applies the remembered look; the stored settings of the user follow and win */
export function applyRememberedLook(doc: Document = document) {
  let raw = ''
  try {
    raw = localStorage.getItem(LOOK_KEY) ?? ''
  } catch {
    /* see above */
  }
  const [mode, colors] = raw.split(' ')
  if (mode === 'light' || mode === 'dark' || mode === 'auto') applyTheme(mode, doc)
  applyColors(colorsOf({ paperrust: { colors } }), doc)
}

/** Tour button in the top bar: shown unless switched off (Settings → Appearance), per user */
export const TOUR_BUTTON_KEY = 'paperrust:tour_button'
export function tourButtonOf(settings: Record<string, any> | null | undefined): boolean {
  const v = settings?.paperrust?.tour_button
  return v !== false && v !== 'false'
}
