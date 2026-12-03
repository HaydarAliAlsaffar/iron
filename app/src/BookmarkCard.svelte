<script lang="ts">
  // The bookmark card under the star: rename the page's bookmark, pick its folder, or remove it. Rust finds
  // the bookmark from the tab's own address; only the new title or folder is sent.
  import { invoke } from '@tauri-apps/api/core';
  import { folderTree, type FolderInfo } from './util';

  let { tab, onclose }: { tab: number | null; onclose: () => void } = $props();
  let title = $state('');
  let id = $state(0); // the bookmark the card opened with: Rust refuses if the page is no longer that one
  let folder = $state<number | null>(null);
  let folders: FolderInfo[] = $state([]);
  let error = $state('');
  const tree = $derived(folderTree(folders));

  $effect(() => {
    tab;
    invoke<{ id: number; title: string; folder_id: number | null }>('bookmark_card', { tab }).then(
      (b) => ((title = b.title), (id = b.id), (folder = b.folder_id)),
      (e) => (error = String(e)),
    );
    invoke<FolderInfo[]>('list_bookmark_folders').then((f) => (folders = f), () => {});
  });
  async function act(cmd: 'bookmark_card_rename' | 'bookmark_card_remove') {
    try {
      await invoke(cmd, cmd === 'bookmark_card_rename' ? { tab, id, title } : { tab, id });
      onclose();
    } catch (e) {
      error = String(e);
    }
  }
  async function move(to: string) {
    const next = to === '' ? null : Number(to);
    try {
      await invoke('bookmark_card_move', { tab, id, folder: next });
      folder = next;
      error = '';
    } catch (e) {
      error = String(e);
    }
  }
</script>

<div class="pane">
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  <input aria-label="Bookmark name" bind:value={title} maxlength="300" onkeydown={(e) => e.key === 'Enter' && act('bookmark_card_rename')} />
  <select aria-label="Folder" value={folder === null ? '' : String(folder)} onchange={(e) => move(e.currentTarget.value)}>
    <option value="">Bookmarks bar</option>
    {#each tree as t (t.f.id)}<option value={String(t.f.id)}>{t.label}</option>{/each}
  </select>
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
