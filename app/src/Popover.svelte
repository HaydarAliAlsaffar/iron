<script lang="ts">
  // A panel with a small arrow to the button it hangs from. It lives in the popover webview
  // (Overlay.svelte), which Rust places over the page (overlay.rs); the box sits SIDE and ABOVE px
  // inside that view, which is the box and its arrow and no more (a press beside it must reach the
  // page, so there is no shadow margin; a hairline edge outlines it). The chrome works out where it goes.
  import { onMount, type Snippet } from 'svelte';
  import { scale } from 'svelte/transition';
  import { quintOut } from 'svelte/easing';
  import { watchDismiss, type Dismiss } from './dismiss';

  let { arrow, label, dismiss, onclose, height = $bindable(0), children }: { arrow: number; label: string; dismiss: Dismiss; onclose: (viaKey: boolean) => void; height?: number; children: Snippet } = $props();
  const W = 300;
  const ABOVE = 6; // overlay.rs ABOVE: room for the arrow
  let el: HTMLElement | undefined = $state();
  const still = typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;

  /** The box's height now (layout is forced, so call it after the DOM has updated). */
  export function measure(): number {
    return el?.offsetHeight ?? 0;
  }

  $effect(() => watchDismiss(dismiss, (t) => !!el?.contains(t), onclose));

  // Keyboard and screen reader users land inside the panel (the pairing boxes already took focus).
  onMount(() => {
    queueMicrotask(() => {
      if (el && !el.contains(document.activeElement)) el.focus();
    });
  });
</script>

<div
  class="popover"
  role="dialog"
  aria-label={label}
  tabindex="-1"
  bind:this={el}
  bind:clientHeight={height}
  style:left="0"
  style:top="{ABOVE}px"
  style:width="{W}px"
  style:transform-origin="{arrow}px 0"
  in:scale={{ start: 0.97, duration: still ? 0 : 250, easing: quintOut }}
>
  <span class="arrow" style:left="{arrow - 6}px" aria-hidden="true"></span>
  {@render children()}
</div>

<style>
  .popover { position: absolute; z-index: 6; box-sizing: border-box; max-height: 380px; display: flex; flex-direction: column; padding: 8px; background: var(--popover); border-radius: 12px; border: 1px solid var(--hairline); outline: none; }
  .arrow { position: absolute; top: -5px; width: 12px; height: 12px; background: var(--popover); border-top: 1px solid var(--hairline); border-left: 1px solid var(--hairline); box-sizing: border-box; border-radius: 2px 0 0 0; transform: rotate(45deg); }
</style>
