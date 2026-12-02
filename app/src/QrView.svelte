<script lang="ts">
  // The QR code of the page's address. Rust makes the picture from its own copy of the tab's address
  // (never from text sent here) and refuses anything but http and https.
  import { invoke } from '@tauri-apps/api/core';

  let { tab }: { tab: number | null } = $props();
  let src = $state('');
  let note = $state('');
  let error = $state('');

  $effect(() => {
    tab;
    src = '';
    invoke<number[]>('qr_code', { tab })
      .then((png) => {
        let s = '';
        for (const b of png) s += String.fromCharCode(b);
        src = `data:image/png;base64,${btoa(s)}`;
        error = '';
      })
      .catch((e) => (error = String(e)));
  });
  async function act(cmd: 'qr_copy' | 'qr_save') {
    try {
      const r = await invoke<string | null>(cmd, { tab });
      note = cmd === 'qr_copy' ? 'Copied.' : `Saved ${r} in Downloads.`;
      error = '';
    } catch (e) {
      error = String(e);
      note = '';
    }
  }
</script>

<div class="pane">
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  {#if src}<img {src} alt="QR code for this page" width="200" height="200" />{/if}
  {#if note}<p class="note" role="status">{note}</p>{/if}
  <span class="acts">
    <button class="copy" disabled={!src} onclick={() => act('qr_copy')}>Copy image</button>
    <button class="save" disabled={!src} onclick={() => act('qr_save')}>Save</button>
  </span>
</div>

<style>
  .pane { display: flex; flex-direction: column; align-items: center; gap: 8px; font-size: 12px; }
  img { image-rendering: pixelated; background: #fff; border-radius: 4px; }
  .note, .err { margin: 0; }
  .err { color: var(--danger, #c0392b); }
  .acts { display: flex; gap: 4px; }
  .acts button { height: 24px; padding: 0 10px; color: var(--accent); }
  .acts button:disabled { opacity: 0.4; }
</style>
