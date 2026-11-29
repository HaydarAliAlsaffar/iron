<script lang="ts" module>
  // seq: the emit this came in (App.svelte drops older ones). A wrong code comes as a new emit.
  export type Pair = { id: number; seq: number; text: string };
</script>

<script lang="ts">
  // The pairing code popover (Phase 5 step 2). macOS shows a 6-digit code when Iron's password helper
  // pairs; Ali types it here. Rust sends the text (Iron's own words). The code goes only to Rust
  // (pw_pair_code), which checks it is 6 digits. It is never logged, and the boxes clear once sent.
  // Chrome only, like every popover: a page cannot draw, read or answer it.
  import { invoke } from '@tauri-apps/api/core';
  import { untrack } from 'svelte';

  let { pair }: { pair: Pair } = $props();
  const N = 6;
  let digits = $state(Array<string>(N).fill(''));
  const boxes: HTMLInputElement[] = $state([]);
  let note = $state('');
  let sending = $state(false);
  const full = $derived(digits.every((d) => /^[0-9]$/.test(d)));

  // A new popover or a wrong code: empty boxes, focus on the first.
  $effect(() => {
    pair.seq;
    untrack(() => {
      digits = Array<string>(N).fill('');
      note = '';
      sending = false;
      queueMicrotask(() => boxes[0]?.focus());
    });
  });

  // Put digits in from box `i` on (typing one, or pasting all six). Anything else is dropped.
  function spread(i: number, text: string) {
    const d = text.replace(/[^0-9]/g, '').slice(0, N - i).split('');
    d.forEach((c, k) => (digits[i + k] = c));
    boxes[Math.min(i + d.length, N - 1)]?.focus();
  }

  function onInput(i: number, e: Event) {
    const el = e.currentTarget as HTMLInputElement;
    const v = el.value;
    digits[i] = '';
    el.value = '';
    spread(i, v);
  }

  function onKey(i: number, e: KeyboardEvent) {
    if (e.key === 'Backspace' && !digits[i] && i > 0) boxes[i - 1]?.focus();
    else if (e.key === 'Enter') connect();
  }

  function onPaste(i: number, e: ClipboardEvent) {
    e.preventDefault();
    spread(i, e.clipboardData?.getData('text') ?? '');
  }

  async function connect() {
    if (!full || sending) return;
    sending = true;
    const code = digits.join('');
    digits = Array<string>(N).fill('');
    try {
      await invoke('pw_pair_code', { id: pair.id, code });
    } catch (e) {
      note = String(e);
      sending = false;
    }
  }

  function cancel() {
    invoke('pw_pair_cancel', { id: pair.id }).catch(() => {});
  }
</script>

<div class="pair">
  <span class="msg" class:danger={!!note}>{note || pair.text}</span>
  <span class="boxes">
    {#each digits as d, i (i)}
      <input class="digit" value={d} bind:this={boxes[i]} inputmode="numeric" autocomplete="off" maxlength={N} aria-label="Digit {i + 1}" disabled={sending} oninput={(e) => onInput(i, e)} onkeydown={(e) => onKey(i, e)} onpaste={(e) => onPaste(i, e)} />
    {/each}
  </span>
  <span class="acts">
    <button class="connect" disabled={!full || sending} onclick={connect}>Connect</button>
    <button class="cancel" onclick={cancel}>Cancel</button>
  </span>
</div>

<style>
  /* The inside of App.svelte's key popover; only existing tokens (docs/DESIGN.md). */
  .pair { display: flex; flex-direction: column; gap: 8px; font-size: 12px; }
  .msg { white-space: normal; }
  .danger { color: var(--danger); }
  .boxes { display: flex; gap: 6px; }
  .digit { width: 30px; height: 32px; padding: 0; text-align: center; font-size: 15px; border: 1px solid var(--hairline); border-radius: 6px; background: var(--field); color: inherit; }
  .digit:focus { background: var(--field-focus); outline: 2px solid var(--accent); outline-offset: -1px; }
  .acts { display: flex; justify-content: flex-end; gap: 4px; }
  button { height: 24px; padding: 0 10px; color: var(--accent); }
</style>
