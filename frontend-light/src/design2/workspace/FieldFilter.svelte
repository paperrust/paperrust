<!-- Menu of the "Fields" filter: conditions on custom fields. The builder is the one of the workflows (loaded when the menu
     opens, together with their texts); conditions that still lack a value do not filter yet. -->
<script lang="ts">
  import { onDestroy } from 'svelte'
  import '../automation/automation.css'
  import CfQuery from '../automation/panels/CfQuery.svelte'
  import { completeCfQuery } from '../lib/filterbar'

  let { value, onchange }: { value: string | null; onchange: (v: string | null) => void } = $props()
  let timer: ReturnType<typeof setTimeout> | undefined
  // svelte-ignore state_referenced_locally
  let last = value
  function change(v: string | null) {
    clearTimeout(timer)
    timer = setTimeout(() => send(v), 350)
    pending = v
  }
  let pending: string | null | undefined
  function send(v: string | null) {
    pending = undefined
    const next = completeCfQuery(v)
    if (next === last) return
    last = next
    onchange(next)
  }
  onDestroy(() => {
    clearTimeout(timer)
    if (pending !== undefined) send(pending)
  })
</script>

<div class="cf"><CfQuery {value} id="d2-cf" onchange={change} /></div>

<style>
  .cf {
    padding: var(--d2-s2);
  }
</style>
