<script lang="ts">
  // Download list for the sidebar. Names and addresses are shown as text only.
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { hostOf } from './util';

  type Download = { id: number; url: string; name: string; state: string; bytes: number; started_ms: number; finished_ms: number | null };
  let rows: Download[] = $state([]);
  let error = $state('');

  const LABELS: Record<string, string> = {
    running: 'Downloading',
    done: 'Done',
    failed: 'Failed',
    waiting: 'Waiting for you to choose a folder',
    recovered: 'Recovered after Iron closed (may be incomplete)',
    kept: 'Not moved: the file is kept in Iron\'s private folder',
    blocked: 'Blocked: the file was changed',
    'no-quarantine': 'Not saved: the macOS safety flag could not be set',
  };

  function size(n: number): string {
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
    return `${(n / 1024 / 1024).toFixed(1)} MB`;
  }

  async function load() {
    try {
      rows = await invoke<Download[]>('list_downloads');
      error = '';
    } catch (e) {
      error = String(e);
    }
  }

  async function reveal(id: number) {
    try {
      await invoke('show_download', { id });
      error = '';
    } catch (e) {
      error = String(e);
    }
  }

  $effect(() => {
    load();
    const off = listen('downloads-changed', () => load());
    return () => {
      off.then((f) => f());
    };
  });
</script>

<div class="pane">
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  <ul class="list">
    {#each rows as r (r.id)}
      <li>
        <div class="row">
          <span class="t">{r.name}</span>
          <span class="u">{LABELS[r.state] ?? r.state}{r.bytes ? ` · ${size(r.bytes)}` : ''} · {hostOf(r.url)}</span>
        </div>
        {#if r.state === 'done'}
          <button class="show" onclick={() => reveal(r.id)}>Show</button>
        {/if}
      </li>
    {:else}
      <li class="empty">No downloads yet.</li>
    {/each}
  </ul>
</div>

<style>
  .show { flex: none; height: 24px; padding: 0 8px; font-size: 12px; color: var(--accent); }
</style>
