<script lang="ts">
  // Passwords (Windows, winpw.rs): the logins in Iron's own vault. Rust sends hosts and usernames only;
  // a password never comes here. Copy and Delete ask Windows Hello first, in Rust.
  import { invoke } from '@tauri-apps/api/core';

  type Login = { id: number; host: string; user: string };
  let logins = $state<Login[]>([]);
  let query = $state('');
  let note = $state('');
  let error = $state('');
  let busy = $state(false);

  const shown = $derived(logins.filter((l) => !query || l.host.includes(query.toLowerCase()) || l.user.toLowerCase().includes(query.toLowerCase())));

  async function load() {
    try {
      logins = await invoke<Login[]>('pw_list');
    } catch (e) {
      error = String(e);
    }
  }
  load();

  async function act(what: () => Promise<unknown>, done: string) {
    busy = true;
    note = error = '';
    try {
      await what();
      note = done;
    } catch (e) {
      error = String(e);
    }
    busy = false;
    load();
  }

  const copy = (l: Login) => act(() => invoke('pw_copy', { id: l.id }), `Copied the password for ${l.host}. It clears in 30 seconds.`);
  const del = (l: Login) => act(() => invoke('pw_delete', { id: l.id }), `Deleted the login for ${l.host}.`);
  async function importCsv() {
    busy = true;
    note = error = '';
    try {
      note = await invoke<string>('pw_import');
    } catch (e) {
      error = String(e);
    }
    busy = false;
    load();
  }
</script>

<div class="pane">
  <input class="find" type="search" placeholder="Search passwords" aria-label="Search passwords" bind:value={query} />
  {#if logins.length === 0}
    <p class="empty">No saved logins yet. Iron asks to save one when you sign in to a site. You can also import a CSV file exported from another browser.</p>
  {/if}
  <ul>
    {#each shown as l (l.id)}
      <li>
        <span class="who"><span class="host">{l.host}</span><span class="user">{l.user || '(no username)'}</span></span>
        <span class="acts">
          <button disabled={busy} onclick={() => copy(l)} title="Copy password (Windows Hello)">Copy</button>
          <button disabled={busy} class="del" onclick={() => del(l)} title="Delete login (Windows Hello)">Delete</button>
        </span>
      </li>
    {/each}
  </ul>
  <button class="go" disabled={busy} onclick={importCsv}>Import from CSV…</button>
  <p class="hint">Passwords are sealed for your Windows account on this PC. Fill, Copy and Delete ask Windows Hello each time.</p>
  {#if note}<p class="ok" role="status">{note}</p>{/if}
  {#if error}<p class="err" role="alert">{error}</p>{/if}
</div>

<style>
  .pane { display: flex; flex-direction: column; gap: 8px; padding: 12px; font-size: 12px; min-height: 0; overflow: auto; }
  .find { height: 26px; padding: 0 8px; }
  ul { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 2px; }
  li { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 6px 4px; border-radius: 6px; }
  li:hover { background: var(--hover, rgba(127, 127, 127, 0.12)); }
  .who { display: flex; flex-direction: column; min-width: 0; }
  .host { font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .user { color: var(--text-2); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .acts { display: flex; gap: 4px; flex-shrink: 0; }
  .acts button { height: 22px; padding: 0 8px; }
  .del { color: var(--danger, #d33); }
  p { margin: 0; }
  .empty, .hint { color: var(--text-2); }
  .ok { color: var(--text-2); }
  .err { color: var(--danger, #d33); }
</style>
