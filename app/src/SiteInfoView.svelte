<script lang="ts">
  // The site info panel: what this site may use (camera, microphone), a Reset button, and the list of
  // every site with a saved choice, the connection line and the site's cookies (Delete site data). Words and sites come from Rust and show as text only; the site key
  // sent back is the one Rust gave (Rust checks it again).
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';

  let { tab }: { tab: number | null } = $props();
  type Entry = { site: string; perm: string; decision: string };
  type Info = { site: string | null; all: Entry[] };
  const PERMS = [
    ['camera', 'Camera'],
    ['microphone', 'Microphone'],
  ] as const;
  let info = $state<Info>({ site: null, all: [] });
  type Site = { connection: string | null; issuer: string | null; site: string | null; cookies: number | null; token: string | null };
  const NONE: Site = { connection: null, issuer: null, site: null, cookies: null, token: null };
  let site = $state<Site>(NONE);
  // The token of the page the question was asked about; Rust refuses it once the tab is on another page.
  let asked = $state<string | null>(null);
  let showAll = $state(false);
  let error = $state('');

  async function load() {
    try {
      info = await invoke<Info>('site_perms', { tab });
      error = '';
    } catch (e) {
      error = String(e);
    }
  }
  // Only the latest answer counts, and a call while one is running is dropped (it asks again when that one ends).
  let seq = 0;
  let busy = false;
  let again = false;
  async function loadSite() {
    if (busy) {
      again = true;
      return;
    }
    busy = true;
    const n = ++seq;
    try {
      const got = tab === null ? NONE : await invoke<Site>('site_info', { tab });
      if (n === seq) {
        site = got;
        if (asked !== null && asked !== site.token) asked = null; // the page changed under the question
      }
    } catch (e) {
      error = String(e);
    }
    busy = false;
    if (again) {
      again = false;
      await loadSite();
    }
  }
  async function wipe() {
    const token = asked;
    asked = null;
    if (token === null) return;
    try {
      await invoke('site_data_clear', { tab, token });
    } catch (e) {
      error = String(e);
    }
    await loadSite();
  }
  async function run(cmd: string, args: Record<string, unknown>) {
    try {
      await invoke(cmd, args);
    } catch (e) {
      error = String(e);
      return;
    }
    await load();
  }
  const mine = $derived(info.all.filter((e) => e.site === info.site));
  const choice = (p: string) => mine.find((e) => e.perm === p)?.decision ?? 'ask';
  const sites = $derived([...new Set(info.all.map((e) => e.site))]);
  const words = (s: string) => info.all.filter((e) => e.site === s).map((e) => `${e.perm} ${e.decision === 'allow' ? 'allowed' : 'blocked'}`).join(', ');

  $effect(() => {
    tab;
    asked = null;
    load();
    loadSite();
  });
  // The tab's own changes (a page commits, a load ends) re-read the connection line; nothing polls.
  $effect(() => {
    const off = listen('site-changed', () => loadSite());
    return () => void off.then((f) => f());
  });
</script>

<div class="pane">
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  {#if !showAll}
    {#if site.connection}
      <p class="site">{site.connection}{site.issuer ? `. Certificate from ${site.issuer}.` : ''}</p>
    {/if}
    {#if site.site && site.cookies !== null}
      <div class="perm">
        <span>{site.cookies === 1 ? '1 cookie in use' : `${site.cookies} cookies in use`}</span>
        {#if asked === null && site.token}<button class="del" onclick={() => (asked = site.token)}>Delete site data</button>{/if}
      </div>
      {#if asked !== null}
        <p class="site">Delete cookies and site data for {site.site} and its subdomains? You will be signed out, and the zoom for this site is reset.</p>
        <span class="acts"><button class="no" onclick={() => (asked = null)}>Cancel</button><button class="yes" onclick={wipe}>Delete</button></span>
      {/if}
    {/if}
    {#if info.site}
      <p class="site">{info.site}</p>
      {#each PERMS as [p, label] (p)}
        <label class="perm">
          <span>{label}</span>
          <select aria-label={label} value={choice(p)} onchange={(e) => run('site_perm_set', { site: info.site, perm: p, decision: e.currentTarget.value })}>
            <option value="ask">Ask</option>
            <option value="allow">Allow</option>
            <option value="block">Block</option>
          </select>
        </label>
      {/each}
      <span class="acts">
        <button class="reset" disabled={!mine.length} onclick={() => run('site_perm_reset', { site: info.site })}>Reset permissions</button>
      </span>
    {:else}
      <p class="site">Choices can be saved on https sites only.</p>
    {/if}
    <span class="acts"><button class="all" onclick={() => (showAll = true)}>All sites</button></span>
  {:else}
    <ul class="list">
      {#each sites as s (s)}
        <li>
          <div class="row">
            <span class="t">{s}</span>
            <span class="u">{words(s)}</span>
          </div>
          <button class="rm" aria-label={`Remove ${s}`} onclick={() => run('site_perm_reset', { site: s })}>Remove</button>
        </li>
      {:else}
        <li class="empty">No saved choices.</li>
      {/each}
    </ul>
    <span class="acts"><button class="back" onclick={() => (showAll = false)}>Back</button></span>
  {/if}
</div>

<style>
  .pane { display: flex; flex-direction: column; gap: 8px; font-size: 12px; }
  .site { margin: 0; overflow-wrap: anywhere; color: var(--text-2); }
  .perm { display: flex; align-items: center; justify-content: space-between; gap: 8px; }
  .perm select { height: 24px; font-size: 12px; color: inherit; background: var(--field); border: 1px solid var(--hairline); border-radius: 4px; }
  .acts { display: flex; justify-content: flex-end; gap: 4px; }
  .acts button, .rm, .del { height: 24px; padding: 0 10px; color: var(--accent); }
  .acts button:disabled { opacity: 0.4; }
  .err { margin: 0; color: var(--danger, #c0392b); }
  .list { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 6px; overflow-y: auto; max-height: 260px; }
  .list li { display: flex; align-items: center; gap: 8px; }
  .row { flex: 1; min-width: 0; display: flex; flex-direction: column; }
  .t { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .u { color: var(--text-2); }
  .empty { color: var(--text-2); }
  .rm { flex: none; }
</style>
