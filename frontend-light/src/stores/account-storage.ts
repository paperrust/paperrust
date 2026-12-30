// Browser storage that holds data of the signed-in account (open documents in sessionStorage, last list filter
// in localStorage). Both survive a logout in the same tab/profile, so every entry is bound to the user id and
// dropped as soon as another account (or nobody) is signed in. No store imports: both UIs call this at boot.

export const OPEN_DOCUMENTS_KEY = 'open-documents-service:openDocuments'
/** Owner (user id) of OPEN_DOCUMENTS_KEY; entries without a matching owner are never loaded. */
export const OPEN_DOCUMENTS_USER_KEY = 'open-documents-service:user'
/** Open document tabs of the PaperRust design (id and title), same owner */
export const DOC_TABS_KEY = 'paperrust:doc_tabs'
export const CURRENT_VIEW_CONFIG = 'document-list-service:currentViewConfig'

type Store = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>

function tab(): Store | null {
  try {
    return typeof sessionStorage !== 'undefined' ? sessionStorage : null
  } catch {
    return null
  }
}
function profile(): Store | null {
  try {
    return typeof localStorage !== 'undefined' ? localStorage : null
  } catch {
    return null
  }
}

/**
 * Bind the open documents of this tab to `userId`. Returns true if the stored entries belong to that user and may
 * be loaded; otherwise they are removed (other account, or older data without an owner) and the tab is claimed.
 */
export function claimOpenDocuments(userId: number | null | undefined, storage: Store | null = tab()): boolean {
  if (!storage) return false
  try {
    const mine = userId != null && storage.getItem(OPEN_DOCUMENTS_USER_KEY) === String(userId)
    if (!mine) {
      storage.removeItem(OPEN_DOCUMENTS_KEY)
      storage.removeItem(DOC_TABS_KEY)
      if (userId == null) storage.removeItem(OPEN_DOCUMENTS_USER_KEY)
      else storage.setItem(OPEN_DOCUMENTS_USER_KEY, String(userId))
    }
    return mine
  } catch {
    return false
  }
}

/** Stored list state of `userId`; a state of another account (or without owner) is removed and not returned. */
export function readListConfig(userId: number | null | undefined, storage: Store | null = profile()): Record<string, any> {
  if (!storage) return {}
  try {
    const s = JSON.parse(storage.getItem(CURRENT_VIEW_CONFIG) ?? 'null')
    if (s && typeof s === 'object' && !Array.isArray(s) && userId != null && s.user === userId) return s
    if (s !== null) storage.removeItem(CURRENT_VIEW_CONFIG)
  } catch {
    try {
      storage.removeItem(CURRENT_VIEW_CONFIG)
    } catch {}
  }
  return {}
}

/** Logout: remove everything of the account from this browser (called before leaving for /accounts/logout/). */
export function clearAccountStorage(session: Store | null = tab(), local: Store | null = profile()) {
  try {
    session?.removeItem(OPEN_DOCUMENTS_KEY)
    session?.removeItem(DOC_TABS_KEY)
    session?.removeItem(OPEN_DOCUMENTS_USER_KEY)
  } catch {}
  try {
    local?.removeItem(CURRENT_VIEW_CONFIG)
  } catch {}
}
