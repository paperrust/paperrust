// Path prefix of the instance behind a reverse proxy (server: PAPERLESS_FORCE_SCRIPT_NAME, pl-server serve.rs
// strip_script_name). The UI is always served under <prefix>/rs/app/…, so the prefix is everything in front of
// that segment. Without a prefix (the normal case) it is '' and every URL is exactly what it was before.

/** '/docs/rs/app/m/inbox' → '/docs'; '/rs/app/…' or a foreign path → '' */
export function scriptPrefix(pathname: string): string {
  const m = /^(.*?)\/rs\/app(?:\/|$)/.exec(pathname)
  const p = m ? m[1].replace(/\/+$/, '') : ''
  // only a clean absolute path: no scheme-relative '//host', no backslashes or control characters
  return /^(\/[A-Za-z0-9._~-]+)+$/.test(p) ? p : ''
}

export const SCRIPT_PREFIX = typeof location !== 'undefined' ? scriptPrefix(location.pathname) : ''

/** Server path from the origin root ('/api/…', '/accounts/logout/', '/rs/docs/…') → path of this instance */
export function withPrefix(path: string, prefix: string = SCRIPT_PREFIX): string {
  return prefix + path
}
