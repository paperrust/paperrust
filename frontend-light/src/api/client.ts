import { SCRIPT_PREFIX, withPrefix } from '../lib/script-prefix'
import { V1Client } from './v1'
import { BASE } from '../router.svelte'

/** Without session → existing login page with return target (docs/ARCHITECTURE-V2.md §Anmeldung). */
export function loginUrl(loc: Location = location): string {
  const next = loc.pathname.startsWith(BASE) ? loc.pathname + loc.search : `${BASE}/`
  return withPrefix(`/accounts/login/?next=${encodeURIComponent(next)}`)
}

export const api = new V1Client({
  // behind a path prefix every API path gets it; '' keeps the previous same-origin behaviour
  base: SCRIPT_PREFIX && typeof location !== 'undefined' ? location.origin + SCRIPT_PREFIX : '',
  onUnauthorized: (status) => {
    if (status === 401) location.href = loginUrl()
  },
})
