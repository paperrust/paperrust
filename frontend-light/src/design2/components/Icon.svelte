<script lang="ts">
  import { ico, icoSize } from '../lib/icons'
  let { name, size = undefined, label = undefined }: { name: string; size?: string; label?: string } = $props()
</script>

<span class="d2-ico" class:large={!!size && parseFloat(size) > 1.2 && size.endsWith('rem')} style:font-size={icoSize(size)} role={label ? 'img' : undefined} aria-label={label}>{@html ico(name)}</span>
