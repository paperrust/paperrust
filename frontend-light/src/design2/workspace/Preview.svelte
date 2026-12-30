<!-- Preview: PDF with pdf.js (component of the classic Light UI, loaded lazily), image, text, otherwise thumbnail. -->
<script lang="ts">
  import { untrack, type Component } from 'svelte'
  import { t } from '../../lib/i18n'
  import { api } from '../../api/client'
  import type { Document } from '../../api/v1'
  import { renderType } from '../api/docs'
  import { docTabs } from '../stores/doctabs.svelte'
  import Icon from '../components/Icon.svelte'
  import { classifyPdfError } from '../lib/pdf-password'
  import type { DocFind } from '../stores/find.svelte'

  // `password`: the one that opened a protected PDF (bound by the document view, which passes it on to the PDF editor)
  // `version`: an older version instead of the current one; `glance`: only a look (hover preview), without controls
  let { doc, password = $bindable(undefined), version = null, glance = false, find = undefined }: { doc: Document; password?: string; version?: number | null; glance?: boolean; find?: DocFind } = $props()
  const src = $derived(api.previewUrl(doc.id, false, version))
  const kind = $derived(renderType(doc.mime_type, !!doc.archived_file_name))
  let Pdf = $state<Component<any> | null>(null)
  let mod: any = $state(null)
  let zoom = $state<string>('page-width')
  let level = $state<string>('1')
  let pages = $state(0)
  // a glance does not touch the page the tab of the document stands on
  const view = untrack(() => (glance ? {} : docTabs.view(doc.id))) as { page?: number }
  let page = $state(view.page ?? 1)
  let text = $state<string | null>(null)
  let failed = $state(false)
  // protected PDF: ask for the password instead of falling back to the thumbnail (like the classic document view)
  let needsPassword = $state(false)
  let wrongPassword = $state(false)
  let tried = $state<string | undefined>(undefined)
  let entry = $state('')
  function onPdfError(e: unknown) {
    const kind = classifyPdfError(e, tried !== undefined)
    if (kind === 'failed') failed = true
    else {
      needsPassword = true
      wrongPassword = kind === 'wrong-password'
    }
  }
  function onPdfLoaded(p: { numPages: number }) {
    pages = p.numPages
    needsPassword = false
    wrongPassword = false
    password = tried
  }
  function submitPassword(e: Event) {
    e.preventDefault()
    if (!entry) return
    // the same password again would not start a new load attempt: keep the hint
    wrongPassword = entry === tried
    tried = entry
  }

  $effect(() => {
    if (kind === 'pdf' && !Pdf)
      Promise.all([import('../../components/common/pdf-viewer/PdfViewer.svelte'), import('../../components/common/pdf-viewer/pdfjs')]).then(([c, m]) => {
        mod = m
        Pdf = c.default
      })
  })
  $effect(() => {
    void src
    page = view.page ?? 1
    pages = 0
    failed = false
    needsPassword = false
    wrongPassword = false
    tried = untrack(() => password)
    entry = ''
    text = null
    if (kind === 'text')
      fetch(src, { credentials: 'same-origin' })
        .then((r) => r.text())
        .then((s) => (text = s))
        .catch(() => (failed = true))
  })

  // find box: the viewer searches all pages and marks the matches
  let viewer = $state<any>(null)
  $effect(() => {
    const f = find
    const v = viewer
    if (!f || !v || needsPassword || failed) return
    f.move = (back) => v.find(f.terms, true, back)
    return () => {
      f.move = null
      f.total = null
    }
  })
  $effect(() => {
    if (!find || !viewer) return
    const terms = find.terms
    untrack(() => {
      find.total = null
      find.current = 0
      viewer.find(terms)
    })
  })
  function onFound(r: { current: number; total: number; done: boolean }) {
    if (!find?.terms.length) return
    find.current = r.current
    if (r.done || r.total) find.total = r.total
  }
  const zoomIn = () => (level = String(Math.min(3, +level + 0.25)))
  const zoomOut = () => (level = String(Math.max(0.25, +level - 0.25)))
</script>

<div class="pv" aria-label={t('common.preview')}>
  {#if kind === 'pdf'}
    {#if Pdf && mod && !failed}
      <pngx-pdf-viewer sh-pdf-viewer="">
        <Pdf bind:this={viewer} onfound={onFound} {src} renderMode={glance ? mod.PdfRenderMode.Single : mod.PdfRenderMode.All} zoomScale={zoom} zoom={level} {page} onpagechange={(p: number) => (view.page = page = p)} password={tried} onafterloadcomplete={onPdfLoaded} onloaderror={onPdfError} />
      </pngx-pdf-viewer>
      {#if needsPassword && glance}
        <div class="pw"><Icon name="file-earmark-lock" size="2rem" /><p>{t('m.workspace.password_protected')}</p></div>
      {:else if needsPassword}
        <form class="pw" onsubmit={submitPassword}>
          <label class="d2-label" for="d2-preview-password">{t('detail.enter_password')}</label>
          <!-- svelte-ignore a11y_autofocus -->
          <input class="d2-input" id="d2-preview-password" type="password" autocomplete="off" autofocus bind:value={entry} aria-invalid={wrongPassword} aria-describedby={wrongPassword ? 'd2-preview-password-error' : undefined} />
          {#if wrongPassword}<p class="err" id="d2-preview-password-error" role="alert">{t('m.workspace.wrong_password')}</p>{/if}
          <button class="d2-btn primary sm" id="d2-preview-password-open" disabled={!entry}>{t('common.proceed')}</button>
        </form>
      {/if}
      {#if !glance}<div class="ctl" role="toolbar" aria-label={t('common.preview')}>
        {#if pages}<span class="pg">{t('m.workspace.page', { PH: page, PH_1: pages })}</span>{/if}
        <button class="d2-btn ghost sm icon" aria-label={t('common.zoom_out')} title={t('common.zoom_out')} onclick={zoomOut}><Icon name="zoom-out" /></button>
        <button class="d2-btn ghost sm icon" aria-label={t('common.zoom_in')} title={t('common.zoom_in')} onclick={zoomIn}><Icon name="zoom-in" /></button>
        <button class="d2-btn sm" aria-pressed={zoom === 'page-fit'} onclick={() => { zoom = zoom === 'page-fit' ? 'page-width' : 'page-fit'; level = '1' }}>{zoom === 'page-fit' ? t('common.fit_width') : t('common.fit_page')}</button>
      </div>{/if}
    {:else if failed}
      <div class="d2-empty"><img class="th" src={api.thumbUrl(doc.id)} alt="" /><p>{t('m.workspace.preview_could_not_loaded')}</p></div>
    {:else}
      <div class="d2-empty" aria-busy="true">{t('common.loading')}</div>
    {/if}
  {:else if kind === 'image' || kind === 'tiff'}
    <div class="img d2-scroll"><img {src} alt={doc.title} /></div>
  {:else if kind === 'text'}
    <pre class="txt d2-scroll" data-find>{text ?? ''}</pre>
  {:else}
    <div class="d2-empty"><img class="th" src={api.thumbUrl(doc.id)} alt="" /><p>{t('m.workspace.no_preview_available_file')}</p></div>
  {/if}
</div>

<style>
  .pv {
    position: relative;
    height: 100%;
    min-height: 0;
    background: var(--d2-surface-2);
  }
  .ctl {
    position: absolute;
    left: 50%;
    bottom: var(--d2-s3);
    transform: translateX(-50%);
    display: flex;
    align-items: center;
    gap: 2px;
    padding: 3px 6px;
    border: 1px solid var(--d2-border);
    border-radius: var(--d2-r-pill);
    background: var(--d2-surface);
    box-shadow: var(--d2-shadow-1);
    white-space: nowrap;
  }
  .pw {
    position: absolute;
    inset: 0;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--d2-s2);
    padding: var(--d2-s4);
    background: var(--d2-surface-2);
  }
  .pw .d2-input {
    max-width: 18rem;
  }
  .pw .err {
    margin: 0;
    font-size: var(--d2-fs-sm);
    color: var(--d2-danger, #b3261e);
  }
  .pg {
    padding: 0 var(--d2-s2);
    font-size: var(--d2-fs-sm);
    color: var(--d2-text-2);
  }
  .img {
    height: 100%;
    padding: var(--d2-s4);
    text-align: center;
  }
  .img img {
    max-width: 100%;
    box-shadow: var(--d2-shadow-1);
  }
  .txt {
    height: 100%;
    margin: 0;
    padding: var(--d2-s4);
    white-space: pre-wrap;
    font-family: var(--d2-mono);
    font-size: var(--d2-fs-sm);
  }
  .th {
    max-width: 200px;
    border: 1px solid var(--d2-border);
  }
  /* matches of the find box, with some of the page above the current one */
  :global(.d2) .pv :global(.textLayer .highlight) {
    --highlight-bg-color: rgb(255 213 0 / 0.45);
    --highlight-selected-bg-color: rgb(255 130 0 / 0.6);
    scroll-margin-top: 96px;
  }
  :global(.d2) .pv :global(.pngx-pdf-viewer-container) {
    padding: var(--d2-s3) 0 56px;
  }
</style>
