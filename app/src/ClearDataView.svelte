<script lang="ts">
  // Clear Browsing Data (Cmd+Shift+Delete). Rust does the work and checks the range name; this only
  // sends the choices. Passwords, bookmarks, downloads and site permissions are never in it.
  import { invoke } from '@tauri-apps/api/core';

  const RANGES = [
    ['hour', 'Last hour'],
    ['day', 'Last 24 hours'],
    ['week', 'Last 7 days'],
    ['all', 'All time'],
  ] as const;

  let range = $state<(typeof RANGES)[number][0]>('hour');
  // Cookies stay unticked by default: clearing them signs you out of sites.
  let history = $state(true);
  let cookies = $state(false);
  let cache = $state(true);
  let busy = $state(false);
  let done = $state('');
  let error = $state('');

  const rangeName = $derived(RANGES.find((r) => r[0] === range)![1].toLowerCase());
  const what = $derived([history && 'browsing history', cookies && 'cookies and site data', cache && 'cached files'].filter(Boolean).join(', '));

  async function clear() {
    busy = true;
    done = error = '';
    try {
      await invoke('clear_browsing_data', { range, history, cookies, cache });
      done = 'Cleared.';
    } catch (e) {
      error = String(e);
    }
    busy = false;
  }
</script>

<div class="pane">
  <label>
    Time range
    <select bind:value={range} aria-label="Time range">
      {#each RANGES as [value, name]}<option {value}>{name}</option>{/each}
    </select>
  </label>
  <label class="row"><input type="checkbox" bind:checked={history} /> History (pages last visited in this range)</label>
  <label class="row"><input type="checkbox" bind:checked={cookies} /> Cookies and site data</label>
  <label class="row"><input type="checkbox" bind:checked={cache} /> Cached files</label>
  <p class="sure" role="status">{what ? `This will clear ${what} from the ${rangeName === 'all time' ? 'whole time range' : rangeName}.` : 'Pick something to clear.'}{cookies ? ' You will be signed out of sites.' : ''}</p>
  <button class="go" disabled={busy || !what} onclick={clear}>Clear data</button>
  {#if done}<p class="ok" role="status">{done}</p>{/if}
  {#if error}<p class="err" role="alert">{error}</p>{/if}
</div>

<style>
  .pane { display: flex; flex-direction: column; gap: 8px; padding: 12px; font-size: 12px; }
  label { display: flex; flex-direction: column; gap: 4px; }
  .row { flex-direction: row; align-items: center; gap: 6px; }
  select { height: 24px; }
  p { margin: 0; }
  .sure { color: var(--text-2); }
  .go { align-self: flex-start; height: 24px; padding: 0 12px; color: var(--accent); }
  .go:disabled { opacity: 0.4; }
  .err { color: var(--danger); }
</style>
