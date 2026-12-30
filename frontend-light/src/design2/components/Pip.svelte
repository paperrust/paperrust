<!-- Status pip: running = blue and blinking, ok = green, failed = red, waiting = hollow, unknown = grey.
     Decoration only: whoever uses it says the state in words as well. -->
<script lang="ts">
  import type { PipState } from '../lib/jobs'
  let { state }: { state: PipState } = $props()
</script>

<span class="pip {state}" data-pip={state} aria-hidden="true"></span>

<style>
  .pip {
    display: block;
    flex: none;
    box-sizing: border-box;
    width: 10px;
    height: 10px;
    border-radius: 50%;
    background: var(--d2-text-3);
  }
  .running {
    background: var(--d2-info);
    animation: blink 1.2s ease-in-out infinite;
  }
  .ok {
    background: var(--d2-ok);
  }
  .failed {
    background: var(--d2-danger);
  }
  .waiting {
    border: 2px solid var(--d2-text-3);
    background: none;
  }
  @keyframes blink {
    50% {
      opacity: 0.2;
    }
  }
</style>
