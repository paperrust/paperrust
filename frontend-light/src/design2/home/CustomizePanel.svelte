<!-- "Customize home page" as a panel at the bottom: not modal, takes its height from the dashboard instead of covering
     it, so the components above stay reachable and are moved directly there (timeline/Overview.svelte). -->
<script lang="ts">
  import { onMount } from 'svelte'
  import { slide } from 'svelte/transition'
  import { t } from '../../lib/i18n'
  import Icon from '../components/Icon.svelte'
  import { LABEL } from './labels'
  import { available, toggleWidget, type WidgetEntry } from './widgets'

  let { list, aiOn, status, onsave, onclose }: { list: WidgetEntry[]; aiOn: boolean; status: string; onsave: (l: WidgetEntry[] | null) => void; onclose: () => void } = $props()
  let el: HTMLElement
  const still = typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches
  onMount(() => {
    const prev = document.activeElement as HTMLElement | null
    el.querySelector<HTMLElement>('input')?.focus({ preventScroll: true })
    return () => prev?.isConnected && prev.focus()
  })
</script>

<section class="panel" id="d2-home-panel" aria-labelledby="d2-home-panel-h" bind:this={el} transition:slide={{ duration: still ? 0 : 200 }}>
  <header>
    <h2 id="d2-home-panel-h">{t('m.home.customize')}</h2>
    <span class="d2-muted st" role="status" aria-live="polite">{status}</span>
    <button class="d2-btn sm" id="d2-hc-reset" onclick={() => onsave(null)}><Icon name="arrow-counterclockwise" />{t('m.home.restore_default')}</button>
    <button class="d2-btn primary sm" id="d2-hc-done" onclick={onclose}>{t('common.done')}</button>
  </header>
  <p class="d2-muted intro">{t('m.home.customize_panel_intro')}</p>
  <ul class="d2-scroll">
    {#each list as w (w.id)}
      {@const [label, hint, icon] = LABEL[w.id]}
      {@const avail = available(w.id, aiOn)}
      <li>
        <label for="d2-hc-{w.id}" class:on={w.on && avail} class:na={!avail}>
          <input type="checkbox" id="d2-hc-{w.id}" checked={w.on && avail} disabled={!avail} aria-describedby="d2-hc-{w.id}-d" onchange={(e) => onsave(toggleWidget(list, w.id, e.currentTarget.checked))} />
          <Icon name={icon} />
          <span><strong>{t(label)}</strong><small class="d2-muted" id="d2-hc-{w.id}-d">{avail ? t(hint) : t('m.home.ask_needs_ai')}</small></span>
        </label>
      </li>
    {/each}
  </ul>
</section>

<style>
  .panel {
    flex: none;
    display: flex;
    flex-direction: column;
    max-height: 45%;
    padding: var(--d2-s3) var(--d2-s4);
    border-top: 1px solid var(--d2-border-strong);
    background: var(--d2-surface);
    box-shadow: var(--d2-shadow-2);
  }
  header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--d2-s2);
  }
  h2 {
    margin: 0;
    font-size: var(--d2-fs-lg);
  }
  .st {
    flex: 1;
    font-size: var(--d2-fs-sm);
  }
  @media (max-width: 767.98px) {
    /* phone: title and Done in the first row, the rest below */
    #d2-hc-done {
      margin-left: auto;
    }
    .st,
    #d2-hc-reset {
      order: 1;
    }
    .st:empty {
      display: none;
    }
  }
  .intro {
    margin: var(--d2-s1) 0 var(--d2-s3);
    font-size: var(--d2-fs-sm);
  }
  ul {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(100%, 230px), 1fr));
    gap: var(--d2-s2);
    margin: 0;
    padding: 0;
    overflow: auto;
    list-style: none;
  }
  label {
    display: flex;
    align-items: center;
    gap: var(--d2-s2);
    height: 100%;
    padding: var(--d2-s2);
    border: 1px solid var(--d2-border);
    border-radius: var(--d2-r1);
    cursor: pointer;
  }
  label.on {
    border-color: var(--d2-accent);
    background: var(--d2-accent-soft);
  }
  label.na {
    cursor: default;
    opacity: 0.7;
  }
  input {
    flex: none;
    accent-color: var(--d2-accent);
  }
  span {
    min-width: 0;
  }
  strong,
  small {
    display: block;
  }
</style>
