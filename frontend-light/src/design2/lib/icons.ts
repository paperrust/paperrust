// Icons of the PaperRust design: Lucide (https://lucide.dev, ISC). The names are those of bootstrap-icons, which the classic
// UI draws: the components used by both write one name, and each design shows its own icon. Which Lucide icon belongs to a
// name: tools/lucide-map.json; tools/icons.mjs makes lucide.generated.ts from it.
import { lucide } from './lucide.generated'

/**
 * Fixed mapping meaning → icon (docs/DESIGN2-ENTWIRREN.md §7: "every icon must fit"). New places
 * take the icon from here, so that the same thing looks the same everywhere and no icon means two things.
 * "stars" (sparkle) only for AI/assistant.
 */
export const SYMBOL = {
  overview: 'grid-1x2',
  inbox: 'inbox',
  documents: 'files',
  document: 'file-earmark',
  tag: 'tag',
  tags: 'tags',
  correspondent: 'person',
  documentType: 'file-earmark-text',
  storagePath: 'folder',
  customField: 'card-text',
  savedView: 'bookmark',
  asnLabels: 'upc-scan',
  scan: 'printer',
  shareLinks: 'link-45deg',
  scanners: 'hdd-stack',
  protection: 'shield-check',
  usersGroups: 'people',
  roles: 'person-badge',
  workflow: 'diagram-3',
  mail: 'envelope',
  tasks: 'list-task',
  logs: 'journal-text',
  trash: 'trash',
  management: 'sliders',
  configuration: 'gear-wide-connected',
  settings: 'gear',
  ai: 'stars',
  conversation: 'chat-left-text',
  notes: 'chat-square-text',
  visibility: 'eye',
  send: 'send',
  upload: 'cloud-arrow-up',
  notifications: 'bell',
  menu: 'list',
  designPaperRust: 'layout-sidebar',
  designClassic: 'layout-three-columns',
  shortcuts: 'keyboard',
  date: 'calendar-event',
} as const satisfies Record<string, string>

// Drawn on a 24px grid with lines 2 wide. Shown at 18px (base.css) with slightly heavier lines (.lucide there), so that they
// are as strong as the text beside them and stay clear on a screen without scaling.
const svg = (name: string, attrs: string) =>
  lucide[name] ? `<svg xmlns="http://www.w3.org/2000/svg" class="lucide" ${attrs} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.25" stroke-linecap="round" stroke-linejoin="round">${lucide[name]}</svg>` : ''

/** Inline SVG without fixed size (size via .d2-ico / font-size), decorative (aria-hidden). */
export const ico = (name: string): string => svg(name, 'aria-hidden="true" focusable="false"')

/** For the classic components inside this design (components/common/bootstrap-icon/icon.ts, setIconSource) */
export const classicIcon = (name: string): string => svg(name, 'width="18" height="18"')

/** Size of an icon: from 1rem up to 1.2rem always 18px, in between the lines get blurry */
export function icoSize(size: string | undefined): string | undefined {
  const rem = size?.endsWith('rem') ? parseFloat(size) : 0
  return rem >= 1 && rem <= 1.2 ? '18px' : size
}

export const iconNames = () => Object.keys(lucide)
