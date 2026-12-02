<script lang="ts">
  // Download list for the sidebar. Names and addresses are shown as text only.
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { hostOf } from './util';

  type Download = { id: number; url: string; name: string; state: string; bytes: number; started_ms: number; finished_ms: number | null };
  let rows: Download[] = $state([]);
  // Bytes so far of running downloads, by id (Rust sends them with downloads-changed).
  type Progress = { id: number; done: number; total: number };
  let prog: Record<number, Progress> = $state({});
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
    stopped: 'Cancelled',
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

  // Every action sends only the row id; Rust looks up the file or address itself.
  async function act(cmd: 'show_download' | 'open_download' | 'cancel_download' | 'retry_download', id: number) {
    try {
      await invoke(cmd, { id });
      error = '';
    } catch (e) {
      error = String(e);
    }
  }

  function running(r: Download): string {
    const p = prog[r.id];
    if (!p || p.done <= 0) return LABELS.running;
    return p.total > 0 ? `${size(p.done)} of ${size(p.total)}` : size(p.done);
  }

  $effect(() => {
    load();
    const off = listen<{ rows?: boolean; progress?: Progress[] } | null>('downloads-changed', (e) => {
      prog = Object.fromEntries((e.payload?.progress ?? []).map((p) => [p.id, p]));
      if (e.payload?.rows !== false) load();
    });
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
          <span class="u">{r.state === 'running' ? running(r) : (LABELS[r.state] ?? r.state)}{r.bytes ? ` · ${size(r.bytes)}` : ''} · {hostOf(r.url)}</span>
          {#if r.state === 'running' && prog[r.id]?.total > 0}
            <progress max={prog[r.id].total} value={prog[r.id].done} aria-label={`${r.name} downloaded`}></progress>
          {/if}
        </div>
        {#if r.state === 'done'}
          <button class="show" onclick={() => act('open_download', r.id)}>Open</button>
          <button class="show" onclick={() => act('show_download', r.id)}>Show</button>
        {:else if r.state === 'running'}
          <button class="show" onclick={() => act('cancel_download', r.id)}>Cancel</button>
        {:else if r.state === 'failed' || r.state === 'stopped'}
          <button class="show" onclick={() => act('retry_download', r.id)}>Retry</button>
        {/if}
      </li>
    {:else}
      <li class="empty">No downloads yet.</li>
    {/each}
  </ul>
</div>

<style>
  .show { flex: none; height: 24px; padding: 0 8px; font-size: 12px; color: var(--accent); }
  progress { width: 100%; height: 4px; margin-top: 4px; accent-color: var(--accent); }
</style>
