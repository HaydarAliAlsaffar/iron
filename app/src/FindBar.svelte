<script lang="ts">
  // The find bar (Phase 7 item 2): one slim bar under the toolbar. Rust asks WebKit to search the
  // page (the find command); no script runs in the page. The text goes only to Rust, as plain text.
  import { invoke } from '@tauri-apps/api/core';
  import { onMount } from 'svelte';

  let { onclose, result }: { onclose: () => void; result: boolean | null } = $props();
  let text = $state('');
  let found = $state<boolean | null>(null);
  let box: HTMLInputElement | undefined;

  // A find from the menu (Cmd+G) answers here too.
  $effect(() => {
    if (result !== null) found = result;
  });

  async function look(backwards: boolean) {
    try {
      found = text ? await invoke<boolean>('find', { text, backwards }) : null;
    } catch {
      found = false;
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
  });
</script>

<div class="bar find" role="search">
  <input aria-label="Find in page" placeholder="Find in page" spellcheck="false" autocomplete="off" bind:this={box} bind:value={text} oninput={() => look(false)} onkeydown={keys} />
  <span class="st" class:miss={found === false} role="status">{found === null ? '' : found ? 'Found' : 'Not found'}</span>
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
