import { expect, it } from 'vitest'
import { sectionFor, visibleSections, type Viewer } from '../manage/sections'
import automation from '../automation/AutomationHost.svelte?raw'
import host from '../manage/ManageHost.svelte?raw'
import { NAV_GROUPS, SECTION_DEFS } from './nav-sections'

const v = (perms: string[], admin = false): Viewer => ({ can: (p, a) => perms.includes(`${a}:${p}`), admin, rolesMode: 'custom' })
const groups = (x: Viewer) => [...new Set(visibleSections(SECTION_DEFS, x).map((s) => s.area))]

it('every page has one entry, a group in the sidebar and a component', () => {
  const paths = SECTION_DEFS.map((s) => s.path)
  expect(new Set(paths).size).toBe(paths.length)
  for (const s of SECTION_DEFS) {
    expect(NAV_GROUPS.some((g) => g.area === s.area), s.path).toBe(true)
    if (s.area === 'automation') expect(automation).toContain(`'${s.path.split('/')[1]}'`)
    else expect(host, s.path).toMatch(new RegExp(`^    '?${s.path}'?: `, 'm'))
  }
})
it('groups appear by permission only', () => {
  expect(groups(v([]))).toEqual([])
  expect(groups(v(['view:tag']))).toEqual(['attributes'])
  expect(groups(v(['delete:document']))).toEqual(['order'])
  // users and configuration stay reserved for administrators
  expect(groups(v(['view:user', 'view:applicationconfiguration']))).toEqual([])
  expect(groups(v([], true))).toEqual(['system'])
})
it('AI settings are for superusers, not for every administrator', () => {
  const ai = (superuser: boolean) => visibleSections(SECTION_DEFS, { ...v([], true), superuser }).some((s) => s.path === 'ai')
  expect(ai(true)).toBe(true)
  expect(ai(false)).toBe(false)
})
it('automation: email fetching needs both permissions, the review list AI', () => {
  const paths = (x: Viewer) => visibleSections(SECTION_DEFS, x).filter((s) => s.area === 'automation').map((s) => s.path)
  expect(paths(v(['view:mailrule']))).toEqual([])
  expect(paths(v(['view:workflow', 'view:mailrule', 'view:document']))).toEqual(['automation/workflows', 'automation/mail'])
  expect(paths({ ...v(['view:document']), ai: true })).toEqual(['automation/review'])
})
it('sub-pages belong to their own entry', () => {
  expect(sectionFor(SECTION_DEFS, 'automation')?.path).toBe('automation/workflows')
  expect(sectionFor(SECTION_DEFS, 'automation/workflows/new')?.path).toBe('automation/workflows')
  expect(sectionFor(SECTION_DEFS, 'automation/mail/3')?.path).toBe('automation/mail')
})
