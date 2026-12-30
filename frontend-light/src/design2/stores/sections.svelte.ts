// Signed-in user as viewer of the sidebar groups and their pages (manage/sections.ts), including the role mode.
import { session } from '../../stores/settings.svelte'
import { aiStatus } from '../ai/status.svelte'
import { fetchRolesMode, rolesModeOf, type RolesMode } from '../manage/sections'

class Sections {
  rolesMode = $state<RolesMode>('classic')
  rolesKnown = $state(false)
  private asked = false

  readonly admin = $derived(!!(session.data?.user?.is_superuser || session.data?.user?.is_staff))
  readonly viewer = $derived({ can: (p: string, a: 'view' | 'add' | 'delete') => session.can(a, p), admin: this.admin, superuser: !!session.data?.user?.is_superuser, rolesMode: this.rolesMode, ai: aiStatus.enabled })

  /** Ask for the role mode once; only administrators see anything that depends on it */
  load() {
    if (this.asked) return
    this.asked = true
    // Switching on the roles page (api/roles.ts) → adjust navigation immediately
    window.addEventListener('paperrust:roles-mode', (e) => {
      this.rolesMode = rolesModeOf(200, { mode: (e as CustomEvent).detail })
      this.rolesKnown = true
    })
    if (!this.admin) {
      this.rolesKnown = true
      return
    }
    void fetchRolesMode().then((m) => {
      this.rolesMode = m
      this.rolesKnown = true
    })
  }
}

export const sections = new Sections()
