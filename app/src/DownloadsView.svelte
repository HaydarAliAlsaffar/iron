<script lang="ts">
  // Download list for the sidebar. Names and addresses are shown as text only.
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { hostOf } from './util';

  type Download = { id: number; url: string; name: string; state: string; bytes: number; started_ms: number; finished_ms: number | null; risky: boolean; autoable: boolean };
  let rows: Download[] = $state([]);
  let search = $state('');
  const shown = $derived(rows.filter((r) => r.name.toLowerCase().includes(search.trim().toLowerCase())));
  // Keep on a risky file hides its warning. Remembered by row id and start time (ids are reused).
  const keepKey = (r: Download) => `dl-keep-${r.id}-${r.started_ms}`;
  let keptTick = $state(0);
  function isKept(r: Download): boolean {
    keptTick;
    try {
      return localStorage.getItem(keepKey(r)) === '1';
    } catch {
      return false;
    }
  }
  function keep(r: Download) {
    try {
      localStorage.setItem(keepKey(r), '1');
    } catch {
      /* the warning just comes back */
    }
    keptTick++;
  }
  // Kinds Iron opens by itself when they finish (Rust keeps the list and refuses anything unsafe).
  let autos: string[] = $state([]);
  const kind = (r: Download) => r.name.split('.').pop()!.toLowerCase();
  async function addAuto(r: Download) {
    try {
      await invoke('add_auto_open', { id: r.id });
      autos = await invoke<string[]>('list_auto_open');
      error = '';
    } catch (e) {
      error = String(e);
    }
  }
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
      autos = await invoke<string[]>('list_auto_open');
      error = '';
    } catch (e) {
      error = String(e);
    }
  }

  // Every action sends only the row id; Rust looks up the file or address itself.
  async function act(cmd: 'show_download' | 'open_download' | 'drag_download' | 'cancel_download' | 'retry_download' | 'delete_download' | 'clear_downloads', id = 0) {
    try {
      await invoke(cmd, cmd === 'clear_downloads' ? {} : { id });
      error = '';
    } catch (e) {
      error = String(e);
    }
  }

  // Drag a finished file out of the list into Finder or another app: a press and a short move starts a native drag
  // in Rust (by row id only). A file with an unanswered warning cannot be dragged.
  let press: { id: number; x: number; y: number } | null = null;
  function canDrag(r: Download): boolean {
    return r.state === 'done' && !(r.risky && !isKept(r));
  }
  function pressRow(e: MouseEvent, r: Download) {
    press = e.button === 0 && canDrag(r) && !(e.target as HTMLElement).closest('button') ? { id: r.id, x: e.clientX, y: e.clientY } : null;
  }
  function moveRow(e: MouseEvent) {
    if (!press) return;
    if (!(e.buttons & 1)) {
      press = null;
      return;
    }
    if (Math.hypot(e.clientX - press.x, e.clientY - press.y) < 6) return;
    const id = press.id;
    press = null;
    act('drag_download', id);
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
  {#if rows.length}
    <div class="bar">
      <input type="search" placeholder="Search downloads" aria-label="Search downloads" bind:value={search} />
      <button class="show clear" onclick={() => act('clear_downloads')}>Clear list</button>
    </div>
  {/if}
  <ul class="list">
    {#each shown as r (r.id)}
      <!-- svelte-ignore a11y_no_noninteractive_element_interactions (a mouse-only drag; Open and Show are the keyboard way) -->
      <li class:drag={canDrag(r)} onmousedown={(e) => pressRow(e, r)} onmousemove={moveRow} onmouseup={() => (press = null)}>
        <div class="row">
          <span class="t">{r.name}</span>
          <span class="u">{r.state === 'running' ? running(r) : (LABELS[r.state] ?? r.state)}{r.bytes ? ` · ${size(r.bytes)}` : ''} · {hostOf(r.url)}</span>
          {#if r.state === 'running' && prog[r.id]?.total > 0}
            <progress max={prog[r.id].total} value={prog[r.id].done} aria-label={`${r.name} downloaded`}></progress>
          {/if}
        </div>
        {#if r.risky && (r.state === 'done' || r.state === 'recovered') && !isKept(r)}
          <p class="warn" role="alert">This type of file can harm your Mac.</p>
          <button class="show keep" onclick={() => keep(r)}>Keep</button>
          <button class="show del" onclick={() => act('delete_download', r.id)}>Delete</button>
        {:else if r.state === 'done'}
          <button class="show" onclick={() => act('open_download', r.id)}>Open</button>
          <button class="show" onclick={() => act('show_download', r.id)}>Show</button>
          {#if r.autoable && !autos.includes(kind(r))}
            <button class="show" onclick={() => addAuto(r)}>Always open files like this</button>
          {/if}
        {:else if r.state === 'running'}
          <button class="show" onclick={() => act('cancel_download', r.id)}>Cancel</button>
        {:else if r.state === 'failed' || r.state === 'stopped'}
          <button class="show" onclick={() => act('retry_download', r.id)}>Retry</button>
        {/if}
      </li>
    {:else}
      <li class="empty">{rows.length ? 'No match.' : 'No downloads yet.'}</li>
    {/each}
  </ul>
</div>

<style>
  .bar { display: flex; gap: 4px; align-items: center; }
  .bar input { flex: 1; margin: 0; }
  .warn { flex-basis: 100%; order: 3; margin: 0; padding: 0 0 4px; font-size: 12px; color: var(--danger, #c0392b); }
  li { flex-wrap: wrap; }
  li.drag { cursor: grab; user-select: none; }
  .show { flex: none; height: 24px; padding: 0 8px; font-size: 12px; color: var(--accent); }
  progress { width: 100%; height: 4px; margin-top: 4px; accent-color: var(--accent); }
</style>
