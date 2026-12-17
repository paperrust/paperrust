/** Keys that activate a focused element with role="button": Enter and Space, without modifiers, not while composing. */
export function isActivationKey(e: { key: string; ctrlKey?: boolean; metaKey?: boolean; altKey?: boolean; isComposing?: boolean; repeat?: boolean }): boolean {
  if (e.ctrlKey || e.metaKey || e.altKey || e.isComposing || e.repeat) return false
  return e.key === 'Enter' || e.key === ' ' || e.key === 'Spacebar'
}
