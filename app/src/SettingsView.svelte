<script lang="ts">
  // Settings (Cmd+,). Each box asks Rust to flip the same switch its View menu item flips, then shows
  // what Rust says is now true, so this pane and the menu never disagree.
  import { invoke } from '@tauri-apps/api/core';
  import { onMount } from 'svelte';
  import { listen } from './events';

  // `free` is shown only: it is not in ROWS, so no box can send it to set_setting.
  type S = { dark: boolean; sleep?: boolean; ask?: boolean; suggest?: 'ask' | 'on' | 'off'; bmbar: boolean; pinch?: boolean; free: boolean };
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
  // Saved addresses (autofill.rs). Read only when Ali opens the list: the first read after an Iron
  // update shows the Keychain's own question. Every field is shown and editable before it is saved.
  type Address = { given: string; family: string; org: string; street1: string; street2: string; street3: string; city: string; state: string; zip: string; country: string; phone: string; email: string };
  const FIELDS: [keyof Address, string][] = [
    ['given', 'First name'], ['family', 'Last name'], ['org', 'Company'], ['street1', 'Street line 1'], ['street2', 'Street line 2'], ['street3', 'Street line 3'],
    ['city', 'City'], ['state', 'State'], ['zip', 'ZIP or postal code'], ['country', 'Country'], ['phone', 'Phone'], ['email', 'Email'],
  ];
  const blank = (): Address => ({ given: '', family: '', org: '', street1: '', street2: '', street3: '', city: '', state: '', zip: '', country: '', phone: '', email: '' });
  let addrs: Address[] | null = $state(null);
  let addrError = $state('');
  // The address being edited: its index (null for a new one), what the list showed, and the draft.
  let edit: { index: number | null; was: Address | null; draft: Address } | null = $state(null);
  const label = (a: Address) => [[a.given, a.family].filter(Boolean).join(' '), a.street1].filter(Boolean).join(', ') || '(empty address)';
  async function addrCall(f: () => Promise<Address[]>) {
    addrError = '';
    try {
      addrs = await f();
      return true;
    } catch (e) {
      addrError = String(e);
      return false;
    }
  }
  const loadAddrs = () => addrCall(() => invoke<Address[]>('address_list'));
  async function saveAddr() {
    if (!edit) return;
    const e = edit;
    if (await addrCall(() => invoke<Address[]>('address_save', { index: e.index, was: e.was, address: e.draft }))) edit = null;
  }
  async function deleteAddr(i: number, a: Address) {
    await addrCall(() => invoke<Address[]>('address_delete', { index: i, was: a }));
  }
  // A native alert asks first (Cancel is the default); a cancel comes back as an empty error.
  const resetAddrs = () => addrCall(() => invoke<Address[]>('address_reset'));
  async function importMe() {
    addrError = '';
    try {
      edit = { index: null, was: null, draft: { ...blank(), ...(await invoke<Address>('address_import_me')) } };
    } catch (e) {
      addrError = String(e);
    }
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
  {#if s}<p class="row free" role="status">Let Claude act without asking: {s.free ? 'On' : 'Off'}. Purchases and sends Iron can spot still ask. Change it in the Agent menu.</p>{/if}
  {#if s?.suggest === 'ask'}<p class="hint">Search suggestions send what you type to Google. They stay off until you choose.</p>{/if}
  {#if autos.length}
    <p class="hint">Opened by itself when the download finishes:</p>
    {#each autos as ext (ext)}
      <div class="row">.{ext} <button onclick={() => removeAuto(ext)} aria-label={`Stop opening .${ext} files by itself`}>Remove</button></div>
    {/each}
  {/if}
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  <h3>Addresses</h3>
  {#if addrs === null}
    <div class="row"><button onclick={loadAddrs}>Show saved addresses</button> <button onclick={resetAddrs}>Reset Saved Addresses</button></div>
    <p class="hint">Edit &gt; AutoFill Address fills them into a form, after you check each value.</p>
  {:else if edit}
    <form class="addr" onsubmit={(e) => { e.preventDefault(); saveAddr(); }}>
      {#each FIELDS as [k, name] (k)}
        <label>{name} <input bind:value={edit.draft[k]} maxlength="200" autocomplete="off" /></label>
      {/each}
      <div class="row"><button type="submit">Save</button> <button type="button" onclick={() => (edit = null)}>Cancel</button></div>
    </form>
  {:else}
    {#each addrs as a, i (i)}
      <div class="row"><span class="name">{label(a)}</span> <button onclick={() => (edit = { index: i, was: a, draft: { ...a } })}>Edit</button> <button onclick={() => deleteAddr(i, a)} aria-label={`Delete ${label(a)}`}>Delete</button></div>
    {/each}
    {#if !addrs.length}<p class="hint">No saved addresses.</p>{/if}
    <div class="row"><button onclick={() => (edit = { index: null, was: null, draft: blank() })}>Add address</button> <button onclick={importMe}>Import My Card from Contacts</button></div>
    <p class="hint">Contacts import is new and not tested on a real card yet. Check every field before you save.</p>
  {/if}
  {#if addrError}<p class="err" role="alert">{addrError}</p>{/if}
</div>

<style>
  .pane { display: flex; flex-direction: column; gap: 8px; padding: 12px; font-size: 12px; }
  .row { display: flex; align-items: center; gap: 6px; }
  p { margin: 0; }
  .hint { color: var(--text-2); }
  .err { color: var(--danger); }
  h3 { margin: 8px 0 0; font-size: 12px; }
  .addr { display: flex; flex-direction: column; gap: 4px; }
  .addr label { display: flex; flex-direction: column; gap: 2px; }
  .name { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
</style>
