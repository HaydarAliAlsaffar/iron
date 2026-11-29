<script lang="ts">
  // History list for the sidebar, with search. Page titles and addresses are shown as text only.
  import { invoke } from '@tauri-apps/api/core';
  import { hostOf } from './util';

  type Entry = { id: number; url: string; title: string; visit_count: number; last_visit_ms: number };
  let { onopen }: { onopen: (url: string) => void } = $props();

  let query = $state('');
  let rows: Entry[] = $state([]);
  let error = $state('');
  let confirming = $state(false);
  let seq = 0;

  async function load() {
    const mine = ++seq;
    try {
      const r = await invoke<Entry[]>('list_history', { query });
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
    await load();
  }

  $effect(() => {
    void query;
    load();
  });
</script>

<div class="pane">
  <input aria-label="Search history" placeholder="Search history" spellcheck="false" bind:value={query} />
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  <ul class="list">
    {#each rows as r (r.id)}
      <li>
        <button class="row" title={new Date(r.last_visit_ms).toLocaleString()} onclick={() => onopen(r.url)}>
          <span class="t">{r.title || r.url}</span>
          <span class="u">{hostOf(r.url)}</span>
        </button>
        <button class="x" aria-label="Delete this entry" onclick={() => run('delete_history', { id: r.id })}>x</button>
      </li>
    {:else}
      <li class="empty">{query ? 'Nothing matches.' : 'No history yet.'}</li>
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
