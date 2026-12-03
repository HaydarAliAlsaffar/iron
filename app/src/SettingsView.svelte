<script lang="ts">
  // Settings (Cmd+,). Each box asks Rust to flip the same switch its View menu item flips, then shows
  // what Rust says is now true, so this pane and the menu never disagree.
  import { invoke } from '@tauri-apps/api/core';
  import { onMount } from 'svelte';
  import { listen } from '@tauri-apps/api/event';

  type S = { dark: boolean; sleep?: boolean; ask?: boolean; suggest?: 'ask' | 'on' | 'off'; bmbar: boolean; pinch?: boolean };
  const ROWS = [
    ['dark', 'Dark pages'],
    ['sleep', 'Sleep background tabs'],
    ['ask', 'Ask where to save each file'],
    ['suggest', 'Search suggestions'],
    ['bmbar', 'Show bookmarks bar'],
    ['pinch', 'Pinch to zoom pages'],
  ] as const;

  let s = $state<S | null>(null);
  let error = $state('');
  // Kinds of download Iron opens by itself when they finish (added from a row in the downloads list).
  let autos: string[] = $state([]);
  async function loadAutos() {
    try {
      autos = await invoke<string[]>('list_auto_open');
    } catch (e) {
      error = String(e);
    }
  }
  async function removeAuto(ext: string) {
    try {
      await invoke('remove_auto_open', { ext });
    } catch (e) {
      error = String(e);
    }
    await loadAutos();
  }

  const on = (k: (typeof ROWS)[number][0]) => (k === 'suggest' ? s?.suggest === 'on' : !!s?.[k]);
  async function load() {
    try {
      s = await invoke<S>('get_settings');
    } catch (e) {
      error = String(e);
    }
  }
  async function flip(k: (typeof ROWS)[number][0], box: HTMLInputElement) {
    error = '';
    try {
      await invoke('set_setting', { name: k, on: box.checked });
    } catch (e) {
      error = String(e);
    }
    await load();
    box.checked = on(k); // a refused change snaps back to the real state
  }
  onMount(() => {
    load();
    loadAutos();
    const off = listen('settings-changed', load); // the menu or the address bar strip changed one
    return () => off.then((f) => f());
  });
</script>

<div class="pane settings">
  {#each ROWS.filter((r) => s && r[0] in s) as [k, label]}
    <label class="row"><input type="checkbox" checked={on(k)} onchange={(e) => flip(k, e.currentTarget)} /> {label}</label>
  {/each}
  {#if s?.suggest === 'ask'}<p class="hint">Search suggestions send what you type to Google. They stay off until you choose.</p>{/if}
  {#if autos.length}
    <p class="hint">Opened by itself when the download finishes:</p>
    {#each autos as ext (ext)}
      <div class="row">.{ext} <button onclick={() => removeAuto(ext)} aria-label={`Stop opening .${ext} files by itself`}>Remove</button></div>
    {/each}
  {/if}
  {#if error}<p class="err" role="alert">{error}</p>{/if}
</div>

<style>
  .pane { display: flex; flex-direction: column; gap: 8px; padding: 12px; font-size: 12px; }
  .row { display: flex; align-items: center; gap: 6px; }
  p { margin: 0; }
  .hint { color: var(--text-2); }
  .err { color: var(--danger); }
</style>
