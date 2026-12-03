<script lang="ts">
  // History list for the sidebar. No search: every visit, newest first, grouped by day, with Delete per visit and per day.
  // A search or a site filter lists pages (one row each), which also reaches pages whose visits are over 90 days old.
  // Page titles and addresses are shown as text only. Every delete is a Rust command.
  import { invoke } from '@tauri-apps/api/core';
  import { hostOf } from './util';

  type Entry = { id: number; url: string; title: string; visit_count: number; last_visit_ms: number };
  type Visit = { id: number; url_id: number; at_ms: number; url: string; title: string; transition: string };
  let { onopen }: { onopen: (url: string) => void } = $props();

  let query = $state('');
  let rows: Entry[] = $state([]);
  let visits: Visit[] = $state([]);
  let more = $state(false); // the visit list may have older visits
  let error = $state('');
  let kept = ''; // the last action's error: a refresh does not clear it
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
  // A search or a site filter shows pages; otherwise visits.
  const paged = $derived(!!query || !!site);
  // Pages that no listed visit points to (their visits are trimmed). Only judged when the visit list is complete.
  const unlisted = $derived(paged || more ? 0 : rows.filter((r) => !visits.some((v) => v.url_id === r.id)).length);
  // Rows come newest first, so each day is one run of rows.
  const days = $derived.by(() => {
    const out: { key: string; label: string; at: number; rows: Entry[]; visits: Visit[] }[] = [];
    const add = (at: number) => {
      const key = dayKey(at);
      if (out.at(-1)?.key !== key) out.push({ key, label: dayLabel(at), at, rows: [], visits: [] });
      return out.at(-1)!;
    };
    if (paged) for (const r of rows) add(r.last_visit_ms).rows.push(r);
    else for (const v of visits) add(v.at_ms).visits.push(v);
    return out;
  });

  async function load() {
    const mine = ++seq;
    try {
      if (paged) {
        const r = await invoke<Entry[]>('list_history', { query, site });
        if (mine === seq) {
          rows = r;
          error = kept;
        }
      } else {
        // Pages too: a page whose visits were trimmed is still history (it keeps Clear history on).
        const [r, p] = await Promise.all([invoke<Visit[]>('list_visits', {}), invoke<Entry[]>('list_history', { query: '', site: '' })]);
        if (mine === seq) {
          visits = r;
          rows = p;
          more = r.length >= 500;
          error = kept;
        }
      }
    } catch (e) {
      error = String(e);
    }
  }

  async function older() {
    const last = visits.at(-1);
    if (!last) return;
    const mine = seq; // a reload while this waits makes the late page stale
    try {
      const r = await invoke<Visit[]>('list_visits', { beforeMs: last.at_ms, beforeId: last.id });
      if (mine !== seq) return;
      visits = [...visits, ...r];
      more = r.length >= 500;
    } catch (e) {
      error = String(e);
    }
  }

  async function run(cmd: string, args: Record<string, unknown> = {}) {
    kept = '';
    try {
      await invoke(cmd, args);
    } catch (e) {
      kept = String(e); // a failed delete step (such as a backup that could not be removed) stays shown after the reload
      error = kept;
    }
    confirming = false;
    dayConfirm = '';
    await load();
  }

  $effect(() => {
    void query;
    void site;
    void paged;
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
        {#if !paged}
          {#if dayConfirm === d.key}
            <button onclick={() => run('delete_history_day', { atMs: d.at })}>Delete all visits this day?</button>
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
          <button class="x" aria-label="Delete this entry" onclick={() => run('delete_history', { id: r.id, url: r.url })}>x</button>
        </li>
      {/each}
      {#each d.visits as v (v.id)}
        <li>
          <div class="row">
            <button class="t" title={new Date(v.at_ms).toLocaleString()} onclick={() => onopen(v.url)}>{v.title || v.url}</button>
            <button class="u" title="Show only this site" onclick={() => (site = hostname(v.url))}>{new Date(v.at_ms).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })} {hostOf(v.url)}</button>
          </div>
          <button class="x" aria-label="Delete this visit" onclick={() => run('delete_visit', { id: v.id, urlId: v.url_id, atMs: v.at_ms })}>x</button>
        </li>
      {/each}
    {:else}
      {#if paged || rows.length === 0}<li class="empty">{paged ? 'Nothing matches.' : 'No history yet.'}</li>{/if}
    {/each}
    {#if unlisted > 0}<li class="empty">Search to find older pages.</li>{/if}
    {#if !paged && more}
      <li><button onclick={older}>Show older</button></li>
    {/if}
  </ul>
  <div class="foot">
    {#if confirming}
      <button onclick={() => run('clear_history')}>Really clear all?</button>
      <button onclick={() => (confirming = false)}>Cancel</button>
    {:else}
      <button onclick={() => (confirming = true)} disabled={rows.length + visits.length === 0}>Clear history</button>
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
