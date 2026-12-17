// PR-286: links and requests stay inside the instance when it is served under a path prefix.
import { describe, expect, it } from 'vitest'
import { scriptPrefix, withPrefix } from './script-prefix'

describe('scriptPrefix', () => {
  it('is empty at the origin root (normal case)', () => {
    expect(scriptPrefix('/rs/app/')).toBe('')
    expect(scriptPrefix('/rs/app')).toBe('')
    expect(scriptPrefix('/rs/app/m/documents/3')).toBe('')
    expect(scriptPrefix('/somewhere/else')).toBe('')
  })
  it('is everything in front of /rs/app', () => {
    expect(scriptPrefix('/paperrust/rs/app/')).toBe('/paperrust')
    expect(scriptPrefix('/a/b/rs/app/m/inbox')).toBe('/a/b')
    expect(scriptPrefix('/paperrust/rs/app')).toBe('/paperrust')
  })
  it('only whole segments and only clean paths', () => {
    expect(scriptPrefix('/x/rs/application/')).toBe('')
    expect(scriptPrefix('//evil.example/rs/app/')).toBe('')
    expect(scriptPrefix('/a b/rs/app/')).toBe('')
  })
})

describe('withPrefix', () => {
  it('builds the paths the UI uses for logout, download and docs', () => {
    expect(withPrefix('/accounts/logout/', '/paperrust')).toBe('/paperrust/accounts/logout/')
    expect(withPrefix('/api/documents/bulk_download/', '/paperrust')).toBe('/paperrust/api/documents/bulk_download/')
    expect(withPrefix('/rs/docs/README.md', '/paperrust')).toBe('/paperrust/rs/docs/README.md')
    expect(withPrefix('/accounts/logout/', '')).toBe('/accounts/logout/')
  })
})

// PR-286 follow-up: pdf.js worker and helper files (built addresses start at the origin root)
describe('builtAssetUrl', () => {
  it('puts the prefix in front of built addresses and leaves the rest alone', async () => {
    const { builtAssetUrl } = await import('../components/common/pdf-viewer/pdfjs')
    expect(builtAssetUrl('/rs/app/assets/pdf.worker.min-abc.mjs', '/paperrust')).toBe('/paperrust/rs/app/assets/pdf.worker.min-abc.mjs')
    expect(builtAssetUrl('/rs/app/assets/pdfjs/wasm/', '/a/b')).toBe('/a/b/rs/app/assets/pdfjs/wasm/')
    expect(builtAssetUrl('/rs/app/assets/x.mjs', '')).toBe('/rs/app/assets/x.mjs')
    expect(builtAssetUrl('/paperrust/rs/app/assets/x.mjs', '/paperrust')).toBe('/paperrust/rs/app/assets/x.mjs')
    expect(builtAssetUrl('https://cdn.example/x.mjs', '/paperrust')).toBe('https://cdn.example/x.mjs')
    expect(builtAssetUrl('//cdn.example/x.mjs', '/paperrust')).toBe('//cdn.example/x.mjs')
    expect(builtAssetUrl('./x.mjs', '/paperrust')).toBe('./x.mjs')
  })
})
