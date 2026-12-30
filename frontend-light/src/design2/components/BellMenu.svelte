<!-- Panel of the bell in the top bar. Background jobs on top: running and waiting ones, failed ones until they are
     dismissed, the last ones that went well (all of them: page File Tasks). Messages below: what the app reported
     about the user's own clicks; they live in this browser tab only. Clearing the messages leaves the jobs alone.
     Loaded on first use (Header.svelte). -->
<script lang="ts">
  import { onMount, tick } from 'svelte'
  import { locale, msg, t } from '../../lib/i18n'
  import { router } from '../../router.svelte'
  import { consumerStatus, FileStatusPhase, FILE_STATUS_MESSAGES } from '../../stores/uploads.svelte'
  import { taskDisplayName, taskResultMessage, taskTypeLabel, triggerSourceLabel } from '../../components/admin/tasks/tasks'
  import { duration, isFailed, isRunning, type Job } from '../lib/jobs'
  import { jobs } from '../stores/jobs.svelte'
  import { session } from '../../stores/settings.svelte'
  import { toastService, type Toast } from '../../stores/toasts.svelte'
  import Icon from './Icon.svelte'
  import Menu from './Menu.svelte'
  import Pip from './Pip.svelte'

  let { onclose, showJobs }: { onclose: () => void; showJobs: boolean } = $props()
  onMount(() => {
    if (!showJobs) return
    jobs.setOpen(true)
    return () => jobs.setOpen(false)
  })

  /** Progress of a document being consumed comes through the websocket */
  const upload = (j: Job) => consumerStatus.consumerStatus.find((s) => s.taskId && s.taskId === j.task_id && s.phase === FileStatusPhase.WORKING)
  const since = (iso: string | null | undefined) => (iso ? duration(jobs.now - Date.parse(iso), locale()) : '')
  function detail(j: Job): string {
    const name = taskDisplayName(j)
    const type = taskTypeLabel(j)
    return [name === type ? '' : type, triggerSourceLabel(j)].filter(Boolean).join(' · ')
  }
  const STATE = { running: msg('admin.tasks.in_progress'), waiting: msg('m.jobs.waiting'), failed: msg('dialog.share_bundle.status_failed'), ok: msg('admin.status.successful') }
  const pip = (j: Job) => (isRunning(j) ? 'running' : j.status === 'pending' ? 'waiting' : isFailed(j) ? 'failed' : 'ok')
  const canDismiss = $derived(session.can('change', 'paperlesstask'))
  const MAX_FAILED = 4
  const MAX_RECENT = 3
  let busy = $state(false)
  async function dismiss(ids?: number[]) {
    busy = true
    try {
      await jobs.dismiss(ids)
    } catch (e) {
      toastService.showError(t('admin.tasks.error_dismissing_tasks'), e)
    }
    busy = false
    await keepFocus()
  }
  /** The pressed button went away: keep the keyboard in the panel */
  async function keepFocus() {
    await tick()
    panel?.closest<HTMLElement>('.d2-menu')?.focus({ preventScroll: true })
  }
  let panel = $state<HTMLElement>()

  // Seen as soon as they are listed, also those that come in while the panel is open
  $effect(() => {
    if (toastService.toasts.some((n) => !n.read)) toastService.markAllRead()
  })
  const LEVEL = { error: 'exclamation-triangle', success: 'check-circle', info: 'info-circle' } as const
  const reason = (n: Toast) => (!n.error ? '' : typeof n.error === 'string' ? n.error : (n.error.message ?? JSON.stringify(n.error.body ?? n.error))).slice(0, 300)
  const opened = Date.now()
  const ago = (d: Date | undefined) => t('m.jobs.ago', { PH: duration(Math.max(jobs.now, opened) - (d?.getTime() ?? opened), locale()) })
  const docOf = (j: Job) => (j.status === 'success' ? j.related_document_ids?.[0] : undefined)
</script>

{#snippet row(j: Job, ids: number[] = [j.id])}
  {@const up = upload(j)}
  {@const doc = docOf(j)}
  <li class="job" class:failed={isFailed(j)} data-status={j.status}>
    <span class="ico">
      <Pip state={pip(j)} /><span class="d2-sr">{t(STATE[pip(j)])}</span>
    </span>
    <div class="txt">
      {#if doc}<a class="name" href={router.href('documents/' + doc)} onclick={onclose}>{taskDisplayName(j)}</a>{:else}<span class="name">{taskDisplayName(j)}{#if ids.length > 1}{' '}×{ids.length}{/if}</span>{/if}
      <span class="sub">{detail(j)}</span>
      {#if up}
        <span class="sub">{FILE_STATUS_MESSAGES[up.message] ? t(FILE_STATUS_MESSAGES[up.message]) : up.message}</span>
        <span class="bar" role="progressbar" aria-label={taskDisplayName(j)} aria-valuemin="0" aria-valuemax="100" aria-valuenow={Math.round(up.getProgress() * 100)}><span style:width="{Math.round(up.getProgress() * 100)}%"></span></span>
      {/if}
      {#if isFailed(j) && taskResultMessage(j)}<span class="sub err" title={taskResultMessage(j)}>{taskResultMessage(j)}</span>{/if}
    </div>
    <span class="when">
      <span>{#if isRunning(j)}{since(j.date_started)}{:else if j.status === 'pending'}{t('m.jobs.waiting')}{:else}{t('m.jobs.ago', { PH: since(j.date_done ?? j.date_created) })}{/if}</span>
      {#if isFailed(j) && canDismiss}<button class="d2-btn sm" type="button" disabled={busy} aria-label="{t('common.dismiss')}: {taskDisplayName(j)}" onclick={() => dismiss(ids)}>{t('common.dismiss')}</button>{/if}
    </span>
  </li>
{/snippet}

<Menu {onclose} label={showJobs ? t('m.bell.title') : t('m.bell.messages')} width="min(380px, calc(100vw - 16px))" maxHeight={760}>
  <div bind:this={panel}>
  {#if showJobs}
  <section id="d2-jobs-list" aria-labelledby="d2-jobs-title">
    <div class="title">
      <h2 id="d2-jobs-title">{t('m.jobs.title')}</h2>
      <a class="d2-btn sm" href={router.href('tasks')} id="d2-jobs-all" onclick={onclose}>{t('m.jobs.all')}</a>
    </div>
    {#if jobs.active.length}
      <ul>{#each jobs.active as j (j.id)}{@render row(j)}{/each}</ul>
    {:else}
      <p class="d2-muted none">{jobs.failed ? t('m.jobs.load_failed') : t('m.jobs.none')}</p>
    {/if}
    {#if jobs.failures.length}
      <div class="d2-menu-label head" id="d2-jobs-failed">
        <span>{t(STATE.failed)} ({jobs.failureCount})</span>
        {#if canDismiss && jobs.failureCount > 1}<button class="d2-btn sm" type="button" id="d2-jobs-dismiss-all" disabled={busy} onclick={() => dismiss()}>{t('common.dismiss_all')}</button>{/if}
      </div>
      <ul>{#each jobs.failures.slice(0, MAX_FAILED) as g (g.job.id)}{@render row(g.job, g.ids)}{/each}</ul>
    {/if}
    {#if jobs.recent.length}
      <div class="d2-menu-label">{t('admin.tasks.recently_completed')}</div>
      <ul>{#each jobs.recent.slice(0, MAX_RECENT) as j (j.id)}{@render row(j)}{/each}</ul>
    {:else if !jobs.loaded && !jobs.failed}
      <p class="d2-muted none" aria-busy="true">{t('common.loading')}</p>
    {/if}
  </section>
  {/if}
  <section class="messages" id="d2-messages" aria-labelledby="d2-messages-title">
    <div class="title" class:stick={showJobs}>
      <h2 id="d2-messages-title">{t('m.bell.messages')}{#if toastService.toasts.length}{' '}({toastService.toasts.length}){/if}</h2>
      {#if toastService.toasts.length}<button class="d2-btn sm" type="button" id="d2-messages-clear" aria-label="{t('common.clear')}: {t('m.bell.messages')}" onclick={() => { toastService.clearToasts(); void keepFocus() }}>{t('common.clear')}</button>{/if}
    </div>
    {#if toastService.toasts.length}
      <ul>
        {#each toastService.toasts as n (n.id)}
          <li class="job note {n.level ?? 'info'}">
            <span class="ico"><Icon name={LEVEL[n.level ?? 'info']} /></span>
            <div class="txt">
              <span class="content">{n.content}</span>
              {#if reason(n)}<span class="sub err" title={reason(n)}>{reason(n)}</span>{/if}
              {#if n.action && n.actionName}<button class="d2-btn sm act" type="button" onclick={() => { n.action?.(); onclose() }}>{n.actionName}</button>{/if}
            </div>
            <span class="when"><span>{ago(n.timestamp)}</span></span>
            <button class="d2-btn ghost sm icon" type="button" aria-label="{t('common.dismiss')}: {n.content}" title={t('common.dismiss')} onclick={() => { toastService.closeToast(n); void keepFocus() }}><Icon name="x-lg" /></button>
          </li>
        {/each}
      </ul>
    {:else}
      <p class="d2-muted none">{t('m.bell.none')}</p>
    {/if}
  </section>
  </div>
</Menu>

<style>
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .job {
    display: flex;
    gap: var(--d2-s2);
    padding: 5px var(--d2-s2);
    font-size: var(--d2-fs-sm);
  }
  .ico {
    flex: none;
    display: grid;
    place-items: center;
    width: 1rem;
    height: 1.25rem;
  }
  .txt {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .name,
  .sub {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .name {
    color: var(--d2-text);
    font-weight: 500;
  }
  .sub {
    color: var(--d2-text-2);
    font-size: var(--d2-fs-xs);
  }
  .sub.err {
    color: var(--d2-danger);
  }
  .when {
    flex: none;
    display: flex;
    flex-direction: column;
    align-items: flex-end;
    gap: 2px;
    color: var(--d2-text-2);
    font-size: var(--d2-fs-xs);
    line-height: 1.25rem;
    font-variant-numeric: tabular-nums;
  }
  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
  .title {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--d2-s2);
    min-height: 36px;
    padding: var(--d2-s1) var(--d2-s2);
    background: var(--d2-surface);
  }
  h2 {
    margin: 0;
    font-size: var(--d2-fs-md);
    font-weight: 600;
  }
  /* The messages stay in view below a long list of jobs, and their heading while they scroll themselves */
  .messages {
    /* no box of its own: the heading can stick to the edge of the whole panel */
    display: contents;
  }
  .stick {
    position: sticky;
    top: calc(-1 * var(--d2-s1));
    bottom: calc(-1 * var(--d2-s1));
    z-index: 1;
    margin-top: var(--d2-s2);
    border-top: 1px solid var(--d2-border);
  }
  .content {
    overflow-wrap: anywhere;
  }
  .act {
    align-self: flex-start;
    margin-top: 2px;
  }
  .note .ico {
    color: var(--d2-info);
  }
  .note.success .ico {
    color: var(--d2-ok);
  }
  .note.error .ico {
    color: var(--d2-danger);
  }
  .none {
    padding: var(--d2-s2);
    font-size: var(--d2-fs-sm);
  }
  .bar {
    height: 4px;
    margin-top: 2px;
    border-radius: 2px;
    background: var(--d2-surface-3);
    overflow: hidden;
  }
  .bar span {
    display: block;
    height: 100%;
    background: var(--d2-accent);
    transition: width 0.2s;
  }
</style>
