<script lang="ts">
  // Home screen for a tab with no page. The chrome draws it over the page area, because it
  // needs our own data and a page in a tab never gets IPC. Titles and addresses come from
  // pages, so they are only ever shown as text.
  import { invoke } from '@tauri-apps/api/core';
  import { onMount } from 'svelte';
  import { hostOf } from './util';

  type Site = { url: string; title: string; icon?: string };
  type Recent = { id: number; url: string; title: string };
  type Background = { mode: string; has_photo: boolean; photo: string | null };

  let { left, top, bookmarks, onopen }: { left: number; top: number; bookmarks: Site[]; onopen: (input: string) => void } = $props();

  const MAX_PHOTO = 15 * 1024 * 1024; // Rust checks again
  const MODES = [
    ['auto', 'Auto'],
    ['dark', 'Dark'],
    ['light', 'Light'],
    ['photo', 'Your photo'],
  ];

  let visited: Site[] = $state([]);
  let recent: Recent[] = $state([]);
  let name = $state('');
  let bg: Background = $state({ mode: 'auto', has_photo: false, photo: null });
  let ready = $state(false);
  let now = $state(new Date());
  let sysDark = $state(false);
  let query = $state('');
  let picker = $state(false);
  let pickError = $state('');
  let fileInput: HTMLInputElement | undefined;
  let pickerBox: HTMLElement | undefined;

  // Your shortcuts live in Rust (home.rs). The two defaults get a generic glyph, not the sites' logos.
  const GLYPHS: Record<string, string> = {
    'https://www.youtube.com/': 'M6 4.5v7l6-3.5z',
    'https://mail.google.com/': 'M2.5 4h11v8h-11zM2.5 4.5l5.5 4.5 5.5-4.5',
  };
  let shortcuts: Site[] = $state([]);
  let adding = $state(false);
  let newTitle = $state('');
  let newAddress = $state('');
  let tileError = $state('');
  const favorites = $derived(
    [...shortcuts, ...bookmarks.filter((b) => !shortcuts.some((s) => host(s.url) === host(b.url)))].slice(0, 16),
  );
  const dark = $derived(bg.mode === 'dark' || bg.mode === 'photo' || (bg.mode === 'auto' && sysDark));
  const picture = $derived(bg.mode === 'photo' && bg.photo ? bg.photo : dark ? '/home/bg-dark.jpg' : '/home/bg-light.jpg');
  const clock = $derived(now.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' }));
  const part = $derived(now.getHours() < 12 ? 'morning' : now.getHours() < 18 ? 'afternoon' : 'evening');

  const host = (url: string) => hostOf(url).replace(/^www\./, '');
  const letter = (url: string) => (host(url).match(/[\p{L}\p{N}]/u)?.[0] ?? '?').toUpperCase();

  async function loadTiles() {
    try {
      shortcuts = (await invoke<Site[]>('home_tiles')).map((t) => ({ ...t, icon: GLYPHS[t.url] }));
    } catch {
      shortcuts = [];
    }
  }

  // Add, remove and restore all go to Rust, which checks the address (http or https only).
  async function tileCmd(cmd: string, args: Record<string, unknown> = {}) {
    tileError = '';
    try {
      await invoke(cmd, args);
      adding = false;
      newTitle = newAddress = '';
    } catch (e) {
      tileError = String(e);
    }
    await loadTiles();
  }

  async function loadBackground() {
    try {
      bg = await invoke<Background>('get_home_background');
    } catch {
      bg = { mode: 'auto', has_photo: false, photo: null };
    }
  }

  async function choose(mode: string) {
    pickError = '';
    // The first time, or to swap the photo, ask for a file. The file picker needs a real click.
    if (mode === 'photo' && (!bg.has_photo || bg.mode === 'photo')) return fileInput?.click();
    try {
      await invoke('set_home_background', { mode });
      await loadBackground();
    } catch (e) {
      pickError = String(e);
    }
  }

  async function picked() {
    const file = fileInput?.files?.[0];
    if (fileInput) fileInput.value = '';
    if (!file) return;
    if (file.size > MAX_PHOTO) {
      pickError = 'That photo is over 15 MB.';
      return;
    }
    try {
      await invoke('set_home_photo', new Uint8Array(await file.arrayBuffer()));
      await loadBackground();
    } catch (e) {
      pickError = String(e);
    }
  }

  function search(e: SubmitEvent) {
    e.preventDefault();
    if (query.trim()) onopen(query);
  }

  const reopen = (id: number) => invoke('reopen_recent', { id }).catch(() => {});

  onMount(() => {
    const dim = matchMedia('(prefers-color-scheme: dark)');
    const onDim = () => (sysDark = dim.matches);
    onDim();
    dim.addEventListener('change', onDim);
    let timer: ReturnType<typeof setTimeout>;
    const tick = () => {
      now = new Date();
      timer = setTimeout(tick, 60_000 - (Date.now() % 60_000) + 50);
    };
    tick();
    const away = (e: Event) => {
      if (picker && !pickerBox?.contains(e.target as Node)) picker = false;
    };
    window.addEventListener('pointerdown', away);
    Promise.allSettled([
      loadTiles(),
      invoke<Site[]>('most_visited').then((r) => (visited = r)),
      invoke<Recent[]>('list_recently_closed').then((r) => (recent = r.slice(0, 5))),
      invoke<string | null>('user_first_name').then((r) => (name = r ?? '')),
      loadBackground(),
    ]).then(() => (ready = true));
    return () => {
      dim.removeEventListener('change', onDim);
      window.removeEventListener('pointerdown', away);
      clearTimeout(timer);
    };
  });
</script>

{#snippet tiles(label: string, sites: Site[], mine = false)}
  <section class="card" aria-label={label}>
    <h2>{label}{#if mine}<button class="link" onclick={() => tileCmd('restore_home_tiles')}>Restore defaults</button>{/if}</h2>
    <div class="grid">
      {#each sites as s (s.url)}
        <div class="cell">
          <button class="tile" title={s.url} onclick={() => onopen(s.url)}>
            <span class="box">{#if s.icon}<svg width="28" height="28" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" aria-hidden="true"><path d={s.icon} /></svg>{:else}{letter(s.url)}{/if}</span>
            <span class="name">{s.title || host(s.url)}</span>
          </button>
          {#if mine && shortcuts.some((t) => t.url === s.url)}
            <button class="rm" aria-label="Remove {s.title || host(s.url)}" title="Remove" onclick={() => tileCmd('remove_home_tile', { url: s.url })}>x</button>
          {/if}
        </div>
      {/each}
      {#if mine}
        <div class="cell">
          <button class="tile" aria-label="Add shortcut" onclick={() => (adding = !adding)}>
            <span class="box">+</span>
            <span class="name">Add</span>
          </button>
        </div>
      {/if}
    </div>
    {#if mine && adding}
      <form class="add" onsubmit={(e) => { e.preventDefault(); tileCmd('add_home_tile', { title: newTitle, address: newAddress }); }}>
        <input aria-label="Name" placeholder="Name" maxlength="40" spellcheck="false" autocomplete="off" bind:value={newTitle} />
        <input aria-label="Address" placeholder="Address (http or https)" spellcheck="false" autocomplete="off" bind:value={newAddress} />
        <button type="submit" disabled={!newAddress.trim()}>Add</button>
        <button type="button" onclick={() => (adding = false)}>Cancel</button>
      </form>
    {/if}
    {#if mine && tileError}<p class="err" role="alert">{tileError}</p>{/if}
  </section>
{/snippet}

<main class="home" class:dark class:light={!dark} style:left="{left}px" style:top="{top}px">
  <img class="bg" src={picture} alt="" />
  <div class="scrim"></div>

  <div class="scroll">
    {#if ready}
    <div class="content">
      <h1 class="clock">{clock}</h1>
      <p class="greet">Good {part}{name ? `, ${name}` : ''}</p>

      <form class="search" onsubmit={search}>
        <svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" aria-hidden="true"><path d="M7 2.5a4.5 4.5 0 1 0 0 9 4.5 4.5 0 0 0 0-9zM10.5 10.5L14 14" /></svg>
        <input aria-label="Search or enter website name" placeholder="Search or enter website name" spellcheck="false" autocomplete="off" bind:value={query} />
      </form>

      {@render tiles('Favorites', favorites, true)}
      {#if visited.length}{@render tiles('Most visited', visited)}{/if}
      {#if recent.length}
        <section class="card list" aria-label="Recently closed">
          <h2>Recently closed</h2>
          {#each recent as r (r.id)}
            <button class="rc" title={r.url} onclick={() => reopen(r.id)}>
              <span class="t">{r.title || host(r.url)}</span>
              <span class="u">{host(r.url)}</span>
            </button>
          {/each}
        </section>
      {/if}
    </div>
    {/if}
  </div>

  <div class="picker" bind:this={pickerBox}>
    {#if picker}
      <div class="menu" role="menu" aria-label="Background">
        {#each MODES as [mode, text] (mode)}
          <button role="menuitemradio" aria-checked={bg.mode === mode} onclick={() => choose(mode)}>
            <span class="tick">{#if bg.mode === mode}<svg width="12" height="12" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 8.5l3.2 3L13 4.5" /></svg>{/if}</span>
            {text}
          </button>
        {/each}
        {#if pickError}<p class="err" role="alert">{pickError}</p>{/if}
      </div>
    {/if}
    <button class="pbtn" title="Background" aria-label="Background" aria-haspopup="menu" aria-expanded={picker} onclick={() => (picker = !picker)}>
      <svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2.5 3h11v10h-11zM2.5 11l3.5-3.5 3 3 2-2 2.5 2.5M10.5 6.2h.01" /></svg>
    </button>
    <input class="file" type="file" accept="image/*" tabindex="-1" aria-hidden="true" bind:this={fileInput} onchange={picked} />
  </div>
</main>

<style>
  /* The text tokens follow the background, not the system, so text is readable on any of them. */
  .home { --glass: rgba(255, 255, 255, 0.55); --glass-2: rgba(255, 255, 255, 0.6); --ease: cubic-bezier(0.22, 1, 0.36, 1); position: absolute; right: 0; bottom: 0; overflow: hidden; color: var(--text); }
  .scroll { position: absolute; inset: 0; overflow-y: auto; display: flex; flex-direction: column; align-items: center; padding: 32px 24px 64px; }
  .home.light { --text: rgba(0, 0, 0, 0.85); --text-2: rgba(0, 0, 0, 0.55); --hairline: rgba(0, 0, 0, 0.1); --shadow: 0 6px 20px rgba(30, 40, 70, 0.1); color-scheme: light; }
  .home.dark { --text: rgba(255, 255, 255, 0.9); --text-2: rgba(255, 255, 255, 0.6); --hairline: rgba(255, 255, 255, 0.12); --shadow: 0 8px 24px rgba(0, 0, 0, 0.4); --glass: rgba(40, 40, 46, 0.5); --glass-2: rgba(255, 255, 255, 0.07); --hover: rgba(255, 255, 255, 0.1); color-scheme: dark; }
  .bg { position: absolute; inset: 0; width: 100%; height: 100%; object-fit: cover; pointer-events: none; }
  .scrim { position: absolute; inset: 0; pointer-events: none; background: rgba(255, 255, 255, 0.12); }
  .dark .scrim { background: linear-gradient(rgba(0, 0, 0, 0.1), rgba(0, 0, 0, 0.3)); }

  .content { margin: auto; width: 100%; display: flex; flex-direction: column; align-items: center; gap: 14px; animation: rise 250ms var(--ease) both; }
  @keyframes rise { from { opacity: 0; transform: translateY(8px); } }
  .clock { margin: 0; font-size: 64px; font-weight: 200; line-height: 1; letter-spacing: -0.02em; font-variant-numeric: tabular-nums; }
  .greet { margin: -4px 0 8px; font-size: 20px; color: var(--text-2); }

  .search, .card, .menu, .pbtn { background: var(--glass); backdrop-filter: blur(24px) saturate(1.5); -webkit-backdrop-filter: blur(24px) saturate(1.5); border: 1px solid var(--hairline); box-shadow: var(--shadow); }
  .search { display: flex; align-items: center; gap: 10px; width: min(560px, 100%); height: 44px; padding: 0 18px; border-radius: 22px; color: var(--text-2); transition: box-shadow 0.25s var(--ease); }
  .search:focus-within { box-shadow: var(--shadow), 0 0 0 2px var(--accent); }
  .search input { flex: 1; min-width: 0; height: 100%; padding: 0; border: 0; background: none; outline: none; font-size: 14px; color: var(--text); }
  .search input::placeholder { color: var(--text-2); }

  .card { width: fit-content; max-width: 100%; padding: 12px 18px 16px; border-radius: 22px; }
  h2 { margin: 0 0 12px 4px; font-size: 12px; font-weight: 500; color: var(--text-2); }
  .grid { display: grid; grid-template-columns: repeat(auto-fill, 84px); justify-content: center; gap: 14px 12px; max-width: calc(8 * 84px + 7 * 12px); }
  .tile { width: 84px; display: flex; flex-direction: column; align-items: center; gap: 8px; border-radius: 16px; }
  .tile:hover:not(:disabled) { background: none; }
  .box { width: 72px; height: 72px; display: grid; place-items: center; border-radius: 16px; font-size: 28px; font-weight: 500; background: var(--glass-2); border: 1px solid var(--hairline); box-shadow: 0 1px 2px rgba(0, 0, 0, 0.08); backdrop-filter: blur(12px); -webkit-backdrop-filter: blur(12px); transition: transform 0.25s var(--ease), box-shadow 0.25s var(--ease); }
  .name { max-width: 100%; font-size: 12px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  @media (prefers-reduced-motion: no-preference) {
    .tile:hover .box, .tile:focus-visible .box { transform: translateY(-2px); box-shadow: var(--shadow); }
  }
  .tile:focus-visible .box { box-shadow: var(--shadow); }

  h2 { display: flex; align-items: baseline; justify-content: space-between; gap: 12px; }
  .link { padding: 0; font-size: 11px; color: var(--text-2); }
  .link:hover:not(:disabled) { background: none; color: var(--text); text-decoration: underline; }
  .cell { position: relative; }
  .rm { position: absolute; top: -4px; right: -2px; width: 20px; height: 20px; display: grid; opacity: 0; place-items: center; border-radius: 10px; font-size: 11px; color: var(--text-2); background: var(--glass); border: 1px solid var(--hairline); }
  .cell:hover .rm, .rm:focus-visible { opacity: 1; }
  .add { display: flex; flex-wrap: wrap; gap: 6px; margin-top: 12px; }
  .add input { flex: 1 1 140px; min-width: 0; height: 28px; padding: 0 8px; border-radius: 8px; border: 1px solid var(--hairline); background: var(--glass-2); color: var(--text); outline: none; }
  .add input:focus { box-shadow: 0 0 0 2px var(--accent); }
  .add button { height: 28px; padding: 0 10px; font-size: 12px; }
  .card .err { margin: 8px 4px 0; font-size: 12px; color: var(--danger); }

  .list { width: min(560px, 100%); padding-bottom: 10px; }
  .rc { width: 100%; display: flex; align-items: baseline; gap: 12px; padding: 7px 8px; border-radius: 10px; text-align: left; }
  .rc .t { flex: 0 1 auto; min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .rc .u { flex: 1; min-width: 0; font-size: 12px; color: var(--text-2); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }

  .picker { position: absolute; right: 16px; bottom: 16px; display: flex; flex-direction: column; align-items: flex-end; gap: 8px; }
  .pbtn { width: 32px; height: 32px; display: grid; place-items: center; border-radius: 16px; color: var(--text-2); }
  .pbtn:hover:not(:disabled) { background: var(--glass); color: var(--text); }
  .menu { width: 168px; padding: 6px; border-radius: 16px; animation: rise 250ms var(--ease) both; }
  .menu button { width: 100%; height: 30px; display: flex; align-items: center; gap: 6px; padding: 0 8px; border-radius: 10px; text-align: left; }
  .tick { width: 14px; display: grid; place-items: center; }
  .menu .err { margin: 4px 8px 2px; font-size: 12px; color: var(--danger); }
  .file { display: none; }
</style>
