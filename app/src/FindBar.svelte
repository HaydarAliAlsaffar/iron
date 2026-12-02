<script lang="ts">
  // The find bar (Phase 7 item 2): one slim bar under the toolbar. Rust asks WebKit to search the
  // page (the find command) and, after a hit, counts the matches with one small script in Iron's own
  // world ("3 of 12"). The text goes only to Rust, as plain text. `initial` is the page's selection (Cmd+E).
  import { invoke } from '@tauri-apps/api/core';
  import { onMount } from 'svelte';

  type Out = { found: boolean; index: number; total: number };
  let { onclose, result, initial = '' }: { onclose: () => void; result: Out | null; initial?: string } = $props();
  let text = $state('');
  let out = $state<Out | null>(null);
  let box: HTMLInputElement | undefined;
  const miss = $derived(out !== null && !out.found);
  const label = $derived(out === null ? '' : !out.found ? 'Not found' : out.index > 0 && out.total > 0 ? `${out.index} of ${out.total}` : 'Found');

  // A find from the menu (Cmd+G) answers here too.
  $effect(() => {
    if (result !== null) out = result;
  });

  async function look(backwards: boolean) {
    try {
      out = text ? await invoke<Out>('find', { text, backwards }) : null;
    } catch {
      out = { found: false, index: 0, total: 0 };
    }
  }

  function keys(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      e.preventDefault();
      onclose();
    } else if (e.key === 'Enter') {
      e.preventDefault();
      look(e.shiftKey);
    }
  }

  onMount(() => {
    box?.focus();
    box?.select();
    if (initial) {
      text = initial;
      look(false);
    }
  });
</script>

<div class="bar find" role="search">
  <input aria-label="Find in page" placeholder="Find in page" spellcheck="false" autocomplete="off" bind:this={box} bind:value={text} oninput={() => look(false)} onkeydown={keys} />
  <span class="st" class:miss role="status">{label}</span>
  <button title="Previous" aria-label="Previous match" onclick={() => look(true)}>Previous</button>
  <button title="Next" aria-label="Next match" onclick={() => look(false)}>Next</button>
  <button title="Done" aria-label="Close find" onclick={onclose}>Done</button>
</div>

<style>
  /* The slim bar look of App.svelte's .bar (styles there are scoped, so it is repeated here). */
  .bar { height: 28px; margin: 0; padding: 0 12px; display: flex; align-items: center; gap: 8px; font-size: 12px; background: var(--win); border-bottom: 1px solid var(--hairline); white-space: nowrap; overflow: hidden; }
  .bar button { height: 20px; padding: 0 8px; color: var(--accent); }
  .find input { width: 240px; height: 20px; padding: 0 8px; border: 1px solid var(--hairline); border-radius: 10px; background: var(--field); color: inherit; }
  .find input:focus { background: var(--field-focus); outline: 2px solid var(--accent); outline-offset: -1px; }
  .st { min-width: 64px; color: var(--text-2); }
  .st.miss { color: var(--danger); }
</style>
