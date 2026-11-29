<script lang="ts">
  // "Sync needs a check" (sync.rs check_list and check_apply). Sync is paused while this is open.
  // Every pick becomes a normal local change. Titles and addresses are shown as text only.
  // Each item starts at the pick the server sends (`keep`): what the merged state says, so deletes
  // stay deleted and newer names stay. Keeping a deleted bookmark is a deliberate choice.
  import { invoke } from '@tauri-apps/api/core';
  import { hostOf } from './util';

  type Item = { url: string; kind: 'here' | 'deleted' | 'gone' | 'added' | 'name' | 'flagged'; keep: boolean; title: string; other: string };
  type Check = { reason: string; items: Item[]; skipped: string[]; digest: string };
  let { ondone }: { ondone: () => void } = $props();

  const LABEL: Record<Item['kind'], string> = {
    here: 'Only on this Mac',
    deleted: 'Deleted on another Mac',
    gone: 'Deleted on this Mac while sync was off',
    added: 'Added on another Mac',
    name: 'Name differs',
    flagged: 'Not synced: rename it',
  };
  const DROP: Record<Item['kind'], string> = {
    here: 'Drop removes it from this Mac.',
    deleted: 'Drop keeps it deleted. Keep brings it back on every Mac.',
    gone: 'Drop keeps it deleted. Keep brings it back.',
    added: 'Drop removes it on every Mac.',
    name: 'Drop uses the other name. Keep uses this one on every Mac.',
    flagged: 'Keep keeps it on this Mac only.',
  };
  function label(i: Item): string {
    // After a restore or copy, "deleted" may be a delete made on this Mac after the backup.
    return i.kind === 'deleted' && check?.reason === 'identity' ? 'Deleted after this backup' : LABEL[i.kind];
  }
  const REASON: Record<string, string> = {
    join: 'This Mac joined a sync group.',
    identity: "This Mac's data looks restored or copied.",
    flagged: "Some bookmarks have names Iron can't sync.",
  };

  let check: Check | null = $state(null);
  let keep: Record<string, boolean> = $state({});
  let error = $state('');
  let busy = $state(false);

  async function load() {
    try {
      check = await invoke<Check>('sync_check');
      keep = Object.fromEntries(check.items.map((i) => [i.url, i.keep]));
      error = '';
    } catch (e) {
      error = String(e);
    }
  }

  async function apply() {
    if (!check) return;
    busy = true;
    const picks = Object.fromEntries(check.items.map((i) => [i.url, keep[i.url] ?? i.keep]));
    try {
      await invoke('sync_check_apply', { picks, digest: check.digest });
      ondone();
    } catch (e) {
      // Reload first (it clears the error), then say why: the new list needs new picks.
      const why = String(e);
      await load();
      error = why;
    }
    busy = false;
  }

  $effect(() => {
    load();
  });
</script>

<div class="pane">
  {#if check}
    <p class="lead">{REASON[check.reason] ?? ''} Each item starts at what your other Macs have. Change any, then press Done. Sync is paused until then.</p>
  {/if}
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  {#if check?.skipped.length}<p class="lead">{check.skipped.length} files could not be read and were left out.</p>{/if}
  <ul class="list">
    {#each check?.items ?? [] as i (i.url)}
      <li class="item">
        <div class="row">
          <span class="k">{label(i)}</span>
          <span class="t">{i.title || i.url}</span>
          {#if i.kind === 'name'}<span class="u">Other Macs: {i.other}</span>{/if}
          <span class="u">{hostOf(i.url)} · {DROP[i.kind]}</span>
        </div>
        <div class="pick" role="group" aria-label="Keep or drop">
          <button aria-pressed={keep[i.url] === true} class:on={keep[i.url] === true} onclick={() => (keep[i.url] = true)}>Keep</button>
          <button aria-pressed={keep[i.url] === false} class:on={keep[i.url] === false} onclick={() => (keep[i.url] = false)}>Drop</button>
        </div>
      </li>
    {:else}
      <li class="empty">{check ? 'Nothing differs. Press Done.' : 'Reading the sync folder…'}</li>
    {/each}
  </ul>
  {#if check}
    <div class="foot">
      <button disabled={busy} onclick={apply}>Done</button>
    </div>
  {/if}
</div>

<style>
  .lead { font-size: 12px; color: var(--text-2); margin: 4px 8px; }
  .item { align-items: flex-start; padding: 4px 0; }
  .k { font-size: 11px; color: var(--text-2); }
  .pick { flex: none; display: flex; gap: 2px; padding: 4px; }
  .pick button { font-size: 11px; padding: 2px 6px; border-radius: 4px; color: var(--text-2); }
  .pick button.on { color: var(--text); background: var(--hover); }
  .foot { padding: 6px 8px; }
</style>
