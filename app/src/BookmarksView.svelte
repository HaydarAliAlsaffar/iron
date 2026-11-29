<script lang="ts">
  // Bookmark list for the sidebar. Titles and addresses are shown as text only.
  import { invoke } from '@tauri-apps/api/core';
  import { hostOf } from './util';

  type Bookmark = { id: number; url: string; title: string; created_ms: number };
  let { onopen, onchange }: { onopen: (url: string) => void; onchange: () => void } = $props();

  let rows: Bookmark[] = $state([]);
  let error = $state('');

  async function load() {
    try {
      rows = await invoke<Bookmark[]>('list_bookmarks');
      error = '';
    } catch (e) {
      error = String(e);
    }
  }

  async function remove(id: number) {
    try {
      await invoke('remove_bookmark', { id });
    } catch (e) {
      error = String(e);
    }
    await load();
    onchange();
  }

  $effect(() => {
    load();
  });
</script>

<div class="pane">
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  <ul class="list">
    {#each rows as r (r.id)}
      <li>
        <button class="row" onclick={() => onopen(r.url)}>
          <span class="t">{r.title || r.url}</span>
          <span class="u">{hostOf(r.url)}</span>
        </button>
        <button class="x" aria-label="Remove this bookmark" onclick={() => remove(r.id)}>x</button>
      </li>
    {:else}
      <li class="empty">No bookmarks yet. Press the star in the address field.</li>
    {/each}
  </ul>
</div>
