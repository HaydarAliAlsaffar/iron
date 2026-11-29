<script lang="ts">
  // What Iron did on the page in the active tab, as logged by Rust. Only facts Rust knows: rules
  // applied and video stalls. Hosts and notes come from Rust, never from the page. Shown as text only.
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';

  type Entry = { id: number; kind: 'scriptlet' | 'hide' | 'watchdog'; host: string; detail: string; can_allow: boolean };
  let { tab }: { tab: number | null } = $props();
  // Claude's activity (memory only, newest first here). No query strings, no typed text.
  type AgentEntry = { id: number; at_ms: number; what: string; url: string; detail: string };
  // Sign-ins lent to Claude's hidden pages (Rust memory only: host and time left, never a cookie).
  type Lent = { id: number; host: string; left_ms: number; sidebar: boolean; ending: boolean };
  let rows: Entry[] = $state([]);
  let agentRows: AgentEntry[] = $state([]);
  let lent: Lent[] = $state([]);
  let error = $state('');
  let note = $state('');

  const TITLES: Record<Entry['kind'], string> = { hide: 'Hide rules', scriptlet: 'Scripts', watchdog: 'Video stall' };

  async function load() {
    if (tab === null) {
      rows = [];
      return;
    }
    try {
      rows = await invoke<Entry[]>('rule_log', { tab });
      error = '';
    } catch (e) {
      error = String(e);
    }
  }

  async function loadAgent() {
    try {
      agentRows = (await invoke<AgentEntry[]>('agent_log')).reverse();
    } catch (e) {
      error = String(e);
    }
  }

  async function loadLent() {
    try {
      lent = await invoke<Lent[]>('agent_borrows');
    } catch (e) {
      error = String(e);
    }
  }

  async function revoke(l: Lent) {
    try {
      await invoke('agent_revoke', { id: l.id });
      error = '';
      note = `Revoked the sign-in for ${l.host}.`;
    } catch (e) {
      error = String(e);
    }
    loadLent();
  }

  // "23 h 59 min left", "4 min left", "under a minute left".
  function left(ms: number) {
    const min = Math.floor(ms / 60000);
    if (min < 1) return 'under a minute left';
    const h = Math.floor(min / 60);
    return h ? `${h} h ${min % 60} min left` : `${min} min left`;
  }

  const time = (ms: number) => new Date(ms).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });

  async function allow(r: Entry) {
    try {
      await invoke('allow_rule', { tab, entry: r.id });
      error = '';
      note = `Allowed on ${r.host}. Reloading.`;
    } catch (e) {
      error = String(e);
    }
  }

  $effect(() => {
    tab;
    note = '';
    load();
    loadAgent();
    loadLent();
    const off = listen('rulelog-changed', () => load());
    // Every lend, revoke and end is logged, so the log's ping also refreshes the list.
    const offAgent = listen('agent-log-changed', () => {
      loadAgent();
      loadLent();
    });
    const tick = setInterval(loadLent, 30000);
    return () => {
      off.then((f) => f());
      offAgent.then((f) => f());
      clearInterval(tick);
    };
  });
</script>

<div class="pane">
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  {#if note}<p class="note" role="status">{note}</p>{/if}
  <ul class="list">
    {#each rows as r (r.id)}
      <li class="log">
        <span class="t">{TITLES[r.kind]}{r.kind === 'watchdog' ? '' : ` on ${r.host}`}</span>
        <span class="u">{r.kind === 'watchdog' ? r.detail : `Applied · ${r.detail}`}</span>
        {#if r.can_allow}<button class="allow" onclick={() => allow(r)}>Allow on this site</button>{/if}
      </li>
    {:else}
      <li class="empty">Nothing to show for this page.</li>
    {/each}
  </ul>
  <h3 class="sect">Agent</h3>
  {#if lent.length}
    <ul class="list" aria-label="Sign-ins lent to Claude">
      {#each lent as l (l.id)}
        <li class="log">
          <span class="t">Signed in as you on {l.host}</span>
          {#if l.ending}
            <span class="u">Ending · {l.sidebar ? 'Claude pane' : 'outside client'}</span>
          {:else}
            <span class="u">{left(l.left_ms)} · {l.sidebar ? 'Claude pane' : 'outside client'}</span>
            <button class="allow" onclick={() => revoke(l)}>Revoke</button>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
  <ul class="list">
    {#each agentRows as a (a.id)}
      <li class="log">
        <span class="t">{a.what}</span>
        <span class="u">{time(a.at_ms)}{a.url ? ` · ${a.url}` : ''}</span>
        {#if a.detail}<span class="u">{a.detail}</span>{/if}
      </li>
    {:else}
      <li class="empty">Claude has done nothing yet.</li>
    {/each}
  </ul>
</div>

<style>
  .log { flex-direction: column; align-items: flex-start; gap: 1px; margin-bottom: 4px; padding: 6px 8px; border-radius: 8px; background: var(--field); }
  .log .t, .log .u { width: 100%; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .log .u { font-size: 11px; color: var(--text-2); }
  .allow { height: 20px; padding: 0; margin: 2px 0 0; white-space: nowrap; align-self: flex-start; width: max-content; text-align: left; font-size: 12px; color: var(--accent); }
  .sect { margin: 10px 8px 4px; font-size: 12px; font-weight: 500; color: var(--text-2); }
  .note { margin: 4px 8px; font-size: 12px; color: var(--text-2); }
</style>
