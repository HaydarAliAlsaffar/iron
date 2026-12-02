<script lang="ts">
  // History list for the sidebar: search, grouped by day, filter by site, delete a day.
  // Page titles and addresses are shown as text only. Every delete is a Rust command.
  import { invoke } from '@tauri-apps/api/core';
  import { hostOf } from './util';

  type Entry = { id: number; url: string; title: string; visit_count: number; last_visit_ms: number };
  let { onopen }: { onopen: (url: string) => void } = $props();

  let query = $state('');
  let rows: Entry[] = $state([]);
  let error = $state('');
  let confirming = $state(false);
  let site = $state(''); // show only this host ('' = all)
  let dayConfirm = $state(''); // the day whose delete is waiting for a second click
  let seq = 0;

  const pad = (n: number) => String(n).padStart(2, '0');
  const dayKey = (ms: number) => {
    const d = new Date(ms);
    return `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`;
  };
  function dayLabel(ms: number) {
    const d = new Date(ms);
    const now = new Date();
    if (dayKey(ms) === dayKey(now.getTime())) return 'Today';
    if (dayKey(ms) === dayKey(new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1).getTime())) return 'Yesterday';
    return `${pad(d.getDate())}/${pad(d.getMonth() + 1)}/${pad(d.getFullYear() % 100)}`;
  }
  const hostname = (url: string) => {
    try {
      return new URL(url).hostname;
    } catch {
      return '';
    }
  };
  // Rows come newest first, so each day is one run of rows.
  const days = $derived.by(() => {
    const out: { key: string; label: string; at: number; rows: Entry[] }[] = [];
    for (const r of rows) {
      const key = dayKey(r.last_visit_ms);
      if (out.at(-1)?.key !== key) out.push({ key, label: dayLabel(r.last_visit_ms), at: r.last_visit_ms, rows: [] });
      out.at(-1)!.rows.push(r);
    }
    return out;
  });

  async function load() {
    const mine = ++seq;
    try {
      const r = await invoke<Entry[]>('list_history', { query, site });
      if (mine === seq) {
        rows = r;
        error = '';
      }
    } catch (e) {
      error = String(e);
    }
  }

  async function run(cmd: string, args: Record<string, unknown> = {}) {
    try {
      await invoke(cmd, args);
    } catch (e) {
      error = String(e);
    }
    confirming = false;
    dayConfirm = '';
    await load();
  }

  $effect(() => {
    void query;
    void site;
    load();
  });
</script>

<div class="pane">
  <input aria-label="Search history" placeholder="Search history" spellcheck="false" bind:value={query} />
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  {#if site}
    <p class="filter">Only {site} <button onclick={() => (site = '')}>Show all</button></p>
  {/if}
  <ul class="list">
    {#each days as d (d.key)}
      <li class="day">
        <span>{d.label}</span>
        {#if !query && !site}
          {#if dayConfirm === d.key}
            <button onclick={() => run('delete_history_day', { atMs: d.at })}>Delete pages last visited this day?</button>
            <button onclick={() => (dayConfirm = '')}>Cancel</button>
          {:else}
            <button onclick={() => (dayConfirm = d.key)}>Delete this day</button>
          {/if}
        {/if}
      </li>
      {#each d.rows as r (r.id)}
        <li>
          <div class="row">
            <button class="t" title={new Date(r.last_visit_ms).toLocaleString()} onclick={() => onopen(r.url)}>{r.title || r.url}</button>
            <button class="u" title="Show only this site" onclick={() => (site = hostname(r.url))}>{hostOf(r.url)}</button>
          </div>
          <button class="x" aria-label="Delete this entry" onclick={() => run('delete_history', { id: r.id })}>x</button>
        </li>
      {/each}
    {:else}
      <li class="empty">{query || site ? 'Nothing matches.' : 'No history yet.'}</li>
    {/each}
  </ul>
  <div class="foot">
    {#if confirming}
      <button onclick={() => run('clear_history')}>Really clear all?</button>
      <button onclick={() => (confirming = false)}>Cancel</button>
    {:else}
      <button onclick={() => (confirming = true)} disabled={rows.length === 0}>Clear history</button>
    {/if}
  </div>
</div>

<style>
  .day { justify-content: space-between; gap: 4px; padding: 6px 8px 2px; min-height: 0; font-size: 12px; font-weight: 500; color: var(--text-2); }
  .day button { height: 20px; padding: 0 6px; font-size: 11px; color: var(--text-2); }
  .row button { max-width: 100%; padding: 0; text-align: left; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .row .u { align-self: flex-start; }
  .row .u:hover { text-decoration: underline; }
  .filter { display: flex; align-items: center; gap: 6px; margin: 0 8px 4px; font-size: 12px; color: var(--text-2); }
  .filter button { height: 20px; padding: 0 6px; font-size: 11px; }
</style>
