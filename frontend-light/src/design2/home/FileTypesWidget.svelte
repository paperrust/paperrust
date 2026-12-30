<!-- "File types" component: documents per file format (GET /api/statistics/) as ranked bars (one hue, the bars are
     named directly) or as a donut (own SVG; colors in fixed order, the smallest types together in gray; the
     legend below lists every type with number and share and scrolls).
     The chart type is chosen while customizing the home page (WidgetBar.svelte). -->
<script lang="ts">
  import { t, locale } from '../../lib/i18n'
  import { api } from '../../api/client'
  import { consumerStatus } from '../../stores/uploads.svelte'
  import type { Statistics } from '../../components/dashboard/widgets/statistics-widget/mime-names'
  import { donutSegments, fileTypeRows, type FileTypeRow } from './filetypes'
  import type { ChartKind } from './widgets'
  import Widget from './Widget.svelte'

  let { chart = 'bar' }: { chart?: ChartKind } = $props()

  let s = $state<Statistics | null>(null)
  let failed = $state(false)
  const nf = $derived(new Intl.NumberFormat(locale()))
  const pf = $derived(new Intl.NumberFormat(locale(), { style: 'percent', maximumFractionDigits: 1 }))
  async function load() {
    try {
      s = await api.get<Statistics>('/api/statistics/')
      failed = false
    } catch {
      failed = true
    }
  }
  $effect(() => {
    load()
    return consumerStatus.onDocumentConsumptionFinished(() => load())
  })
  const rows = $derived(fileTypeRows(s?.document_file_type_counts, t('common.other')))
  const max = $derived(Math.max(1, ...rows.map((r) => r.count)))
  const total = $derived(rows.reduce((n, r) => n + r.count, 0))
  const segments = $derived(donutSegments(rows.map((r) => r.share)))
  const color = (r: FileTypeRow, i: number) => (r.mime === null || i > 4 ? 'var(--d2-text-3)' : `var(--d2-chart-${i + 1})`)
  const tip = (r: FileTypeRow) => `${r.name}: ${nf.format(r.count)} (${pf.format(r.share)})`
  /** Legend: every type on its own; types without their own slice belong to the last one ("Other") */
  const all = $derived(fileTypeRows(s?.document_file_type_counts, t('common.other'), Infinity))
  const sliceOf = (i: number) => Math.min(i, rows.length - 1)
  /** Under the pointer: slice and, from the legend, the exact type */
  let hot = $state<{ slice: number; row: FileTypeRow } | null>(null)
</script>

<Widget id="filetypes" title={t('m.home.file_types')} icon="file-earmark">
  {#if failed}
    <p class="d2-muted" role="alert">{t('common.error')}</p>
  {:else if !s}
    <p class="d2-muted">{t('common.loading')}</p>
  {:else if rows.length === 0}
    <p class="d2-muted">{t('common.no_documents_found')}</p>
  {:else if chart === 'donut'}
    <div class="donut" id="d2-filetypes-donut">
      <svg viewBox="0 0 120 120" aria-hidden="true">
        {#each rows as r, i (r.mime ?? '')}
          <!-- Gap longer than the ring: with exactly 100 in total, rounding let the dash start again before 12 o'clock.
               A single type is a plain circle without a seam -->
          <!-- svelte-ignore a11y_no_static_element_interactions -->
          <circle
            cx="60"
            cy="60"
            r="48"
            pathLength="100"
            style:stroke={color(r, i)}
            stroke-dasharray={rows.length > 1 ? `${segments[i].len} 200` : undefined}
            stroke-dashoffset={-segments[i].start}
            class:dim={hot !== null && hot.slice !== i}
            onmouseenter={() => (hot = { slice: i, row: r })}
            onmouseleave={() => (hot = null)}
          ><title>{tip(r)}</title></circle>
        {/each}
        <text x="60" y="60" class="num">{nf.format(hot?.row.count ?? total)}</text>
        <text x="60" y="76" class="cap">{hot?.row.label ?? t('common.documents')}</text>
      </svg>
      <!-- Focusable so that a long legend also scrolls with the keyboard -->
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="legend d2-scroll" role="group" aria-label={t('m.home.file_types')} tabindex={all.length > 6 ? 0 : undefined}>
        <table aria-label={t('m.home.file_types_hint')}>
          <tbody>
            {#each all as r, i (r.mime)}
              <tr title={tip(r)} class:hot={hot !== null && (hot.row.mime === r.mime || (hot.row.mime === null && sliceOf(i) === hot.slice))} onmouseenter={() => (hot = { slice: sliceOf(i), row: r })} onmouseleave={() => (hot = null)}>
                <th scope="row"><span class="sw" style:background={color(rows[sliceOf(i)], sliceOf(i))}></span>{r.label}</th>
                <td class="n">{nf.format(r.count)}</td>
                <td class="n d2-muted">{pf.format(r.share)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    </div>
  {:else}
    <table aria-label={t('m.home.file_types_hint')}>
      <tbody>
        {#each rows as r (r.mime ?? '')}
          <tr title={tip(r)}>
            <th scope="row">{r.label}</th>
            <td class="bar" aria-hidden="true"><span style:width={`${(r.count / max) * 100}%`}></span></td>
            <td class="n">{nf.format(r.count)}</td>
            <td class="n d2-muted">{pf.format(r.share)}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
</Widget>

<style>
  table {
    width: 100%;
    border-collapse: collapse;
    font-size: var(--d2-fs-sm);
  }
  th,
  td {
    padding: 6px 0;
    font-weight: 500;
    text-align: left;
    white-space: nowrap;
  }
  th {
    max-width: 120px;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .bar {
    width: 100%;
    padding: 6px var(--d2-s3);
  }
  .bar span {
    display: block;
    min-width: 3px;
    height: 14px;
    border-radius: 0 4px 4px 0;
    background: var(--d2-info);
  }
  tr:hover .bar span {
    filter: brightness(1.12);
  }
  .n {
    padding-left: var(--d2-s2);
    text-align: right;
    font-variant-numeric: tabular-nums;
  }
  .donut {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--d2-s4);
  }
  svg {
    flex: none;
    width: 184px;
    height: 184px;
  }
  circle {
    fill: none;
    stroke-width: 16;
    transform: rotate(-90deg);
    transform-origin: 60px 60px;
    transition: opacity 0.12s;
  }
  circle.dim {
    opacity: 0.35;
  }
  text {
    fill: var(--d2-text);
    text-anchor: middle;
    pointer-events: none;
  }
  .num {
    font-size: 22px;
    font-weight: 700;
  }
  .cap {
    fill: var(--d2-text-2);
    font-size: 9px;
  }
  .legend {
    width: 100%;
    max-height: 222px; /* six and a half rows: the cut row shows that there is more */
    overflow-y: auto;
  }
  .legend:focus-visible {
    outline: 2px solid var(--d2-accent);
    outline-offset: 2px;
  }
  .legend th,
  .legend td {
    padding: 7px var(--d2-s2);
  }
  .legend th {
    width: 100%;
    max-width: 0;
  }
  .legend tr + tr {
    border-top: 1px solid var(--d2-border);
  }
  .legend .hot {
    background: var(--d2-surface-2);
  }
  .sw {
    display: inline-block;
    width: 10px;
    height: 10px;
    margin-right: var(--d2-s2);
    border-radius: 3px;
  }
</style>
