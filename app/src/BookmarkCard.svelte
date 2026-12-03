<script lang="ts">
  // The bookmark card under the star: rename the page's bookmark, or remove it. Rust finds the bookmark
  // from the tab's own address; only the new title is sent. No folders (that needs a schema change).
  import { invoke } from '@tauri-apps/api/core';

  let { tab, onclose }: { tab: number | null; onclose: () => void } = $props();
  let title = $state('');
  let id = $state(0); // the bookmark the card opened with: Rust refuses if the page is no longer that one
  let error = $state('');

  $effect(() => {
    tab;
    invoke<{ id: number; title: string }>('bookmark_card', { tab }).then(
      (b) => ((title = b.title), (id = b.id)),
      (e) => (error = String(e)),
    );
  });
  async function act(cmd: 'bookmark_card_rename' | 'bookmark_card_remove') {
    try {
      await invoke(cmd, cmd === 'bookmark_card_rename' ? { tab, id, title } : { tab, id });
      onclose();
    } catch (e) {
      error = String(e);
    }
  }
</script>

<div class="pane">
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  <input aria-label="Bookmark name" bind:value={title} maxlength="300" onkeydown={(e) => e.key === 'Enter' && act('bookmark_card_rename')} />
  <span class="acts">
    <button class="remove" onclick={() => act('bookmark_card_remove')}>Remove</button>
    <button class="done" onclick={() => act('bookmark_card_rename')}>Done</button>
  </span>
</div>

<style>
  .pane { gap: 8px; font-size: 12px; }
  .acts { display: flex; justify-content: flex-end; gap: 4px; }
  .acts button { height: 24px; padding: 0 10px; color: var(--accent); }
  .remove { color: var(--danger, #c0392b); }
</style>
