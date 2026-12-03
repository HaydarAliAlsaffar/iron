<script lang="ts">
  // Bookmark list for the sidebar, as a tree of folders. Titles, names and addresses are shown as text only.
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { hostOf, folderAsk, folderTree, type FolderInfo } from './util';

  type Bookmark = { id: number; url: string; title: string; created_ms: number; folder_id: number | null };
  let { onopen, onchange }: { onopen: (url: string) => void; onchange: () => void } = $props();

  let rows: Bookmark[] = $state([]);
  let folders: FolderInfo[] = $state([]);
  let error = $state('');
  let newName = $state('');
  let newParent = $state<number | null>(null);
  let renaming = $state<number | null>(null);
  let asking = $state<FolderInfo | null>(null); // Delete folder, waiting for OK
  const tree = $derived(folderTree(folders));

  async function load() {
    try {
      rows = await invoke<Bookmark[]>('list_bookmarks');
      folders = await invoke<FolderInfo[]>('list_bookmark_folders'); // a refused action's message stays through this reload
    } catch (e) {
      error = String(e);
    }
  }

  async function run(cmd: string, args: Record<string, unknown>) {
    error = '';
    try {
      await invoke(cmd, args);
    } catch (e) {
      error = String(e);
    }
    asking = null;
    await load();
    onchange();
  }

  const remove = (r: Bookmark) => run('remove_bookmark', { id: r.id, url: r.url });
  const move = (r: Bookmark, to: string) => run('move_bookmark', { id: r.id, url: r.url, folder: to === '' ? null : Number(to) });
  async function addFolder() {
    const name = newName;
    newName = '';
    await run('add_bookmark_folder', { parent: newParent, name });
  }
  const rename = (f: FolderInfo, name: string) => ((renaming = null), run('rename_bookmark_folder', { id: f.id, oldName: f.name, name }));
  // An empty folder goes at once; one with something in it asks first (Cancel has the focus).
  const del = (f: FolderInfo) => (f.bookmarks + f.folders > 0 ? (asking = f) : run('delete_bookmark_folder', { id: f.id, name: f.name, digest: f.digest }));

  $effect(() => {
    load();
    const off = listen('bookmarks-changed', load);
    return () => {
      off.then((f) => f());
    };
  });
</script>

{#snippet bookmark(r: Bookmark, depth: number)}
  <li style:padding-left="{depth * 12}px">
    <button class="row" onclick={() => onopen(r.url)}>
      <span class="t">{r.title || r.url}</span>
      <span class="u">{hostOf(r.url)}</span>
    </button>
    <select class="mv" aria-label="Move to folder" value={r.folder_id === null ? '' : String(r.folder_id)} onchange={(e) => move(r, e.currentTarget.value)}>
      <option value="">Bookmarks bar</option>
      {#each tree as t (t.f.id)}<option value={String(t.f.id)}>{t.label}</option>{/each}
    </select>
    <button class="x" aria-label="Remove this bookmark" onclick={() => remove(r)}>x</button>
  </li>
{/snippet}

<div class="pane">
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  <div class="newf">
    <input aria-label="New folder name" placeholder="New folder" maxlength="100" bind:value={newName} onkeydown={(e) => e.key === 'Enter' && addFolder()} />
    <select aria-label="Inside" value={newParent === null ? '' : String(newParent)} onchange={(e) => (newParent = e.currentTarget.value === '' ? null : Number(e.currentTarget.value))}>
      <option value="">Bookmarks bar</option>
      {#each tree as t (t.f.id)}<option value={String(t.f.id)}>{t.label}</option>{/each}
    </select>
    <button onclick={addFolder}>Add folder</button>
  </div>
  {#if asking}
    <!-- svelte-ignore a11y_autofocus -->
    <div class="ask" role="alertdialog" aria-label="Delete folder">
      <span>{folderAsk(asking)}</span>
      <button autofocus onclick={() => (asking = null)} onkeydown={(e) => e.key === 'Escape' && (asking = null)}>Cancel</button>
      <button class="danger" onclick={() => asking && run('delete_bookmark_folder', { id: asking.id, name: asking.name, digest: asking.digest })}>Delete</button>
    </div>
  {/if}
  <ul class="list">
    {#each tree as t (t.f.id)}
      <li class="folder" style:padding-left="{t.depth * 12}px">
        {#if renaming === t.f.id}
          <!-- svelte-ignore a11y_autofocus -->
          <input class="fname" aria-label="Folder name" value={t.f.name} maxlength="100" autofocus onblur={() => (renaming = null)} onkeydown={(e) => { if (e.key === 'Enter') rename(t.f, e.currentTarget.value); else if (e.key === 'Escape') renaming = null; }} />
        {:else}
          <span class="row fold"><span class="t">{t.f.name}</span></span>
          <button class="act" onclick={() => (renaming = t.f.id)}>Rename</button>
          <button class="act" onclick={() => del(t.f)}>Delete</button>
        {/if}
      </li>
      {#each rows.filter((r) => r.folder_id === t.f.id) as r (r.id)}{@render bookmark(r, t.depth + 1)}{/each}
    {/each}
    {#each rows.filter((r) => r.folder_id === null) as r (r.id)}{@render bookmark(r, 0)}{:else}
      {#if !tree.length}<li class="empty">No bookmarks yet. Press the star in the address field.</li>{/if}
    {/each}
  </ul>
</div>

<style>
  .newf, .ask { display: flex; gap: 4px; align-items: center; padding: 0 8px 4px; font-size: 12px; }
  .newf input { flex: 1; min-width: 0; margin: 0; }
  .ask { flex-wrap: wrap; }
  .newf button, .ask button, .act { height: 24px; padding: 0 8px; font-size: 12px; color: var(--text-2); }
  .danger { color: var(--danger, #c0392b); }
  .mv { flex: none; max-width: 90px; font-size: 11px; }
  .fold .t { font-weight: 600; }
  .fname { flex: 1; margin: 0 8px; }
</style>
