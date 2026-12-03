<script lang="ts">
  // The popover webview's page (see overlay.rs). The chrome says what to show (overlay_show); this only
  // draws it, tells Rust its height so the view fits, and asks to close. Chrome and popover are both
  // Iron's own files; page text never gets here. Names and words come from Rust and show as text only.
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { onMount, tick } from 'svelte';
  import Popover from './Popover.svelte';
  import PairBar, { type Pair } from './PairBar.svelte';
  import RuleLogPanel from './RuleLogPanel.svelte';
  import DownloadsView from './DownloadsView.svelte';
  import SiteInfoView from './SiteInfoView.svelte';
  import QrView from './QrView.svelte';
  import BookmarkCard from './BookmarkCard.svelte';
  import type { Dismiss } from './dismiss';

  type Spec = {
    kind: 'pair' | 'pick' | 'save' | 'note' | 'rulelog' | 'downloads' | 'siteinfo' | 'qr' | 'bookmark';
    gen: number;
    arrow: number;
    tab: number | null;
    pair: Pair | null;
    pick: { id: number; host: string; names: string[] } | null;
    save: { id: number; host: string; update: boolean; name: string } | null;
    note: string | null;
  };
  const LABEL = { pair: 'Pair Iron with Passwords', pick: 'Pick a login', save: 'Save login', note: 'Passwords', rulelog: 'What Iron did on this page', downloads: 'Downloads', siteinfo: 'Site permissions', qr: 'QR code for this page', bookmark: 'Bookmark' };
  let spec = $state<Spec | null>(null);
  let pop: { measure(): number } | undefined = $state();
  let height = $state(0);
  let pickIndex = $state(0);
  const pickId = $derived(spec?.pick?.id);
  $effect(() => {
    pickId;
    pickIndex = 0;
  });
  const dismiss = $derived<Dismiss>(spec?.kind === 'pair' ? 'none' : spec?.kind === 'pick' || spec?.kind === 'save' ? 'chrome' : 'all');

  const close = (viaKey: boolean) => spec && invoke('overlay_close', { refocus: viaKey, gen: spec.gen }).catch(() => {});
  const pickLogin = () => spec?.pick && invoke('pw_pick', { id: spec.pick.id, index: pickIndex }).catch(() => {});
  const cancelPick = () => spec?.pick && invoke('pw_pick_cancel', { id: spec.pick.id }).catch(() => {});
  // A refused answer (the question closed meanwhile) closes the bar rather than leaving it up.
  const saveLogin = (yes: boolean) => spec?.save && invoke(yes ? 'pw_save' : 'pw_save_no', { id: spec.save.id }).catch(() => close(false));

  // Rust moves the view into the window when it gets a height: send one for every new state (the box
  // may be the same one, so the bound height alone would not change), and again when it grows.
  async function report(h: number) {
    await tick();
    const m = pop?.measure() || h;
    if (spec && m > 0) invoke('overlay_size', { h: m }).catch(() => {});
  }
  $effect(() => {
    spec;
    report(0);
  });
  $effect(() => {
    if (height > 0) report(height);
  });

  onMount(() => {
    const off = listen<Spec | null>('overlay-state', (e) => (spec = e.payload));
    // The first state may have come before this page was ready to listen.
    invoke<Spec | null>('overlay_state').then((s) => (spec ??= s), () => {});
    return () => {
      off.then((f) => f());
    };
  });
</script>

{#if spec}
  <Popover bind:this={pop} bind:height arrow={spec.arrow} label={LABEL[spec.kind]} {dismiss} onclose={close}>
    {#if spec.kind === 'pair' && spec.pair}
      <PairBar pair={spec.pair} />
    {:else if spec.kind === 'pick' && spec.pick}
      <div class="pw">
        <span>Fill which login on {spec.pick.host}?</span>
        <select class="pick-login" aria-label="Login" bind:value={pickIndex}>
          {#each spec.pick.names as n, i (i)}<option value={i}>{n}</option>{/each}
        </select>
        <span class="acts"><button class="pick-fill" onclick={pickLogin}>Fill</button><button onclick={cancelPick}>Cancel</button></span>
      </div>
    {:else if spec.kind === 'save' && spec.save}
      <div class="pw">
        <span>{spec.save.update ? `Update password for ${spec.save.name}?` : `Save login for ${spec.save.host}?`}</span>
        <span class="acts"><button class="save-login" onclick={() => saveLogin(true)}>Save</button><button onclick={() => saveLogin(false)}>Not now</button></span>
      </div>
    {:else if spec.kind === 'note'}
      <div class="pw" role="status">
        <span>{spec.note}</span>
        <span class="acts"><button onclick={() => close(false)}>OK</button></span>
      </div>
    {:else if spec.kind === 'rulelog'}
      <RuleLogPanel tab={spec.tab} />
    {:else if spec.kind === 'downloads'}
      <DownloadsView />
    {:else if spec.kind === 'siteinfo'}
      <SiteInfoView tab={spec.tab} />
    {:else if spec.kind === 'qr'}
      <QrView tab={spec.tab} />
    {:else if spec.kind === 'bookmark'}
      <BookmarkCard tab={spec.tab} onclose={() => close(false)} />
    {/if}
  </Popover>
{/if}

<style>
  /* See through: the view is just the box and its arrow, so a press beside it reaches the page. */
  :global(html), :global(body) { background: transparent; }
  .pw { display: flex; flex-direction: column; gap: 8px; font-size: 12px; }
  .pw select { height: 24px; font-size: 12px; color: inherit; background: var(--field); border: 1px solid var(--hairline); border-radius: 4px; }
  .pw .acts { display: flex; justify-content: flex-end; gap: 4px; }
  .pw button { height: 24px; padding: 0 10px; color: var(--accent); }
</style>
