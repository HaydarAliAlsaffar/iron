<script lang="ts" module>
  // seq: the number of the emit this came in (App.svelte drops older ones). Reported back with the
  // buttons, so Rust binds them to this exact question.
  export type Confirm = { id: number; seq: number; kind: 'site' | 'once' | 'stop' | 'borrow'; origin: string; path: string; action: string; reason: string; label: string };
  // Every report gets the next number (across bars), so Rust drops one that arrives late.
  let reports = 0;
</script>

<script lang="ts">
  // The agent confirm bar (Phase 3 step 2). Rust raises a confirm and sends it here; this bar asks
  // Ali, in Iron's own words, before Claude acts. Rust cleans every string (page words and the
  // address are untrusted), and they are only ever shown as text.
  // The allow buttons have no click handler on purpose: Rust takes Ali's real mouse press and release
  // on the button from the event monitor, and that is the answer. A key press or a script click does
  // nothing. Rust only needs to know which question this is (id and emit number), where each button
  // is (agent_bar) and where the origin row (and an upload's details line) ends.
  // The buttons stay disabled for the first second, and while the full address or details are not on screen.
  // Deny always works, by mouse or key (saying no is safe).
  // The bar is always first in the slim stack, so its buttons sit on the row Rust pins (y 92 to 116).
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { onMount, untrack } from 'svelte';

  let { confirm, rows = $bindable(3) }: { confirm: Confirm; rows?: number } = $props();
  const SLIM = 28; // one slim row, as in App.svelte
  const PAD = 10; // top and bottom padding (Rust's button row: 82 + 10, 24 tall)
  const ARM_MS = 1100; // Rust ignores presses for 1000 ms; a little more here so a click never lands early
  const HIDDEN = 'Make the window taller to see the full address and details.';
  type Choice = 'allow' | 'session' | 'always' | 'deny';
  const buttons: Partial<Record<Choice, HTMLButtonElement | null>> = $state({});
  let originEl: HTMLParagraphElement | undefined = $state();
  let detailEl: HTMLParagraphElement | undefined = $state();
  let textH = $state(0);
  let armed = $state(false);
  let hidden = $state(false);
  let note = $state('');
  // An upload's label (file, size, field) gets a line of its own (confirm.rs Action::Upload words).
  // It is never cut and must be on screen before Allow works, like the origin.
  const ownLine = $derived(confirm.action === 'upload a file');

  // Whole slim rows, at least three; more if a long origin wraps.
  $effect(() => {
    rows = Math.max(3, Math.ceil((textH + 2 * PAD) / SLIM));
  });

  // Tell Rust where each button is and where the origin row (and the details line) ends.
  function report() {
    if (!originEl) return;
    const origin = originEl.getBoundingClientRect().bottom;
    const detail = detailEl ? detailEl.getBoundingClientRect().bottom : null;
    hidden = Math.max(origin, detail ?? 0) > innerHeight;
    const list = (Object.entries(buttons) as [Choice, HTMLButtonElement | null][])
      .filter(([, b]) => b)
      .map(([choice, b]) => {
        const r = b!.getBoundingClientRect();
        return { choice, x: r.left, y: r.top, w: r.width, h: r.height };
      });
    invoke('agent_bar', { id: confirm.id, seq: confirm.seq, n: ++reports, buttons: list, origin, detail }).catch(() => {});
  }
  // A new confirm: clear the note and start the arm delay.
  $effect(() => {
    confirm.id;
    untrack(() => {
      note = '';
      armed = false;
    });
    const t = setTimeout(() => (armed = true), ARM_MS);
    return () => clearTimeout(t);
  });
  // Report when the confirm (or its emit), its buttons or its height change.
  $effect(() => {
    confirm.id;
    confirm.seq;
    textH;
    rows;
    detailEl;
    report();
  });
  onMount(() => {
    addEventListener('resize', report);
    // Why Rust refused a click (too soon, dragged off, address off screen).
    const off = listen<{ id: number; text: string }>('agent-confirm-note', (e) => {
      if (e.payload.id === confirm.id) note = e.payload.text;
    });
    return () => {
      removeEventListener('resize', report);
      off.then((f) => f());
    };
  });

  async function deny() {
    try {
      note = '';
      await invoke('agent_answer', { id: confirm.id, choice: 'deny' });
    } catch (e) {
      note = String(e);
    }
  }
</script>

<div class="agentbar" role="alertdialog" aria-label="Claude asks first" style:height="{rows * SLIM}px" style:padding="{PAD}px 12px">
  <div class="text" bind:clientHeight={textH}>
    <p class="line">{#if confirm.kind === 'site'}Let Claude use this site?{:else if confirm.kind === 'borrow'}Let Claude use your sign-in for this site?{:else if confirm.kind === 'stop'}Iron stopped a step after Claude's {confirm.action}. Go on to:{:else}Claude wants to {confirm.action} on this site:{/if}</p>
    <p class="origin" bind:this={originEl}>{confirm.origin}</p>
    {#if note || hidden}
      <p class="line why danger" role="alert">{note || HIDDEN}</p>
    {:else}
      <p class="line why">{confirm.reason}{#if confirm.label && !ownLine} <bdi>"{confirm.label}"</bdi>{/if}<span class="path">{confirm.path}</span></p>
    {/if}
    {#if confirm.label && ownLine}<p class="why detail" bind:this={detailEl}><bdi>{confirm.label}</bdi></p>{/if}
  </div>
  <div class="buttons">
    {#if confirm.kind === 'site'}
      <button data-answer="session" disabled={!armed || hidden} bind:this={buttons.session}>Allow this session</button>
      <button data-answer="always" disabled={!armed || hidden} bind:this={buttons.always}>Always allow</button>
      <button data-answer="deny" bind:this={buttons.deny} onclick={deny}>No</button>
    {:else}
      <button data-answer="allow" disabled={!armed || hidden} bind:this={buttons.allow}>{confirm.kind === 'stop' ? 'Continue' : 'Allow'}</button>
      <button data-answer="deny" bind:this={buttons.deny} onclick={deny}>{confirm.kind === 'stop' ? 'Leave it' : 'Deny'}</button>
    {/if}
  </div>
</div>

<style>
  /* Only existing tokens (docs/DESIGN.md). Disabled buttons use app.css's 35% opacity. */
  .agentbar { box-sizing: border-box; display: flex; align-items: flex-start; gap: 8px; background: var(--win); border-bottom: 1px solid var(--hairline); overflow: hidden; }
  .text { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
  p { margin: 0; }
  .line { font-size: 13px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  /* The origin is never cut: it wraps instead, and the bar grows by whole rows. */
  .origin { font-size: 15px; font-weight: 600; overflow-wrap: anywhere; }
  .why { font-size: 12px; color: var(--text-2); }
  .why.danger { color: var(--danger); }
  /* An upload's details are never cut either. */
  .detail { overflow-wrap: anywhere; }
  .path { margin-left: 8px; }
  .buttons { flex: none; display: flex; gap: 4px; }
  button { height: 24px; padding: 0 8px; font-size: 13px; color: var(--accent); }
</style>
