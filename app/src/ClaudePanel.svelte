<script lang="ts">
  // Ask Claude about the page in the active tab. The page text is read by Rust only when you press
  // Ask. The answer comes from Rust on a Channel, piece by piece, and is shown as plain text only
  // (never HTML or Markdown): Claude's answer can repeat page text, and page text is untrusted.
  // The run lives in claudeTask.svelte.ts, not here, so closing the pane does not lose it: the
  // chrome shows a pill for it and this pane shows it again when it opens.
  // An answer belongs to one tab and one document: App.svelte tells the task (claudeTask.svelte.ts)
  // about every tab or page change, also while this pane is closed, and the task drops the answer.
  // The chat keeps its earlier turns, and each message sends them to Claude (what the pane shows is
  // what Claude remembers). New chat clears it. An empty chat's first message continues the chat used
  // last in this window (another tab's, maybe closed), with one line saying so; New chat starts clean.
  // "Let Claude act" (off each time the pane opens) picks agent mode for the next question: Claude
  // gets Iron's agent tools instead of the page text, the tab is shared with it, and Iron asks before
  // risky steps in its own confirm bar. Its run belongs to the task, not the page, so a tab switch or
  // a new page does not stop or clear it. Agent mode needs the switch on every time (a / command
  // in Ask mode gets told to turn it on). With act on, a project picker loads a DevVault project's memory.
  // Each tab has its own sidebar and chat (01/12/26). `owner` is the tab whose chat this pane shows:
  // the active tab, or for a tab Claude opened in a job, the tab the job was asked from. App.svelte
  // makes the chat before it shows the pane. Only one run goes at a time: while it runs in another
  // tab's chat, this pane says where and offers to switch there.
  import { onMount } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { task, chats, ask as send, stop, sync, newChat, carry } from './claudeTask.svelte';

  let { tab, free, owner, url, doc, title, onswitch }: { tab: number | null; free: boolean; owner: number; url: string; doc: number; title: string; onswitch: () => void } = $props();
  const c = $derived(chats[owner]);
  // The run is this chat's, or another tab's.
  const elsewhere = $derived(task.busy && task.owner !== null && task.owner !== owner);
  const mine = $derived(task.busy && !elsewhere);
  const shown = $derived(task.owner === owner && (mine || task.pill !== 'none'));
  // The chat used last in this window, which this empty chat's first message continues.
  const pending = $derived(carry(owner));

  // Project names only (claude_projects); Rust checks the name again on every ask.
  let projects: string[] = $state([]);
  onMount(() => {
    sync();
    invoke<string[]>('claude_projects').then((p) => (projects = p)).catch(() => {});
  });

  let log: HTMLDivElement | undefined = $state();

  function ask() {
    if (task.busy || tab === null || !c.draft.trim()) return;
    send({ tab, owner, url, doc, title, question: c.draft, act: c.act, project: c.project });
    c.draft = '';
  }

  function keys(e: KeyboardEvent) {
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      ask();
    }
  }

  // Keep the newest words in view as they stream in, unless Ali scrolled up to read.
  let pinned = true;
  $effect(() => {
    void c.answer, c.history.length, c.question;
    if (log && pinned) log.scrollTop = log.scrollHeight;
  });
</script>

<div class="pane claude">
  {#if free}<p class="note free" role="status">Claude acts without asking. Purchases and sends Iron can spot still ask.</p>{/if}
  <div class="log" bind:this={log} onscroll={() => log && (pinned = log.scrollHeight - log.scrollTop - log.clientHeight < 24)} aria-live="polite" aria-busy={mine}>
    {#if c.from}<p class="note">Continues your chat in {c.from}.</p>{/if}
    {#each c.history as t}
      {#if t.q}<div class="me">{t.q}</div>{/if}
      {#if t.a}<div class="reply">{t.a}</div>{/if}
      {#if t.note}<p class="note">{t.note}</p>{/if}
    {/each}
    {#if c.question}<div class="me">{c.question}</div>{/if}
    {#if c.answer || mine}<div class="reply answer">{c.answer}</div>{/if}
    {#if shown}
      <p class="state" role="status"><span class="dot" class:off={!task.busy}></span><span class="st">{task.busy ? (task.acting ? 'Working in' : 'Reading') : task.pill === 'done' ? 'Finished in' : 'Stopped in'} {task.title || 'the tab'}</span></p>
    {/if}
    {#if c.note}<p class="note" role="status">{c.note}</p>{/if}
    {#if elsewhere}
      <p class="busy" role="status"><span class="st">Claude is busy in {task.title || 'another tab'}</span><button class="go" onclick={onswitch}>Switch</button></p>
    {/if}
    {#if !c.history.length && !c.question && !c.answer && !mine && !c.note && !elsewhere}
      <div class="empty">
        <p>Ask about this page</p>
        <p class="hint">Or turn on Let Claude act and say what to do.</p>
        {#if pending}<p class="hint">Continues your chat in {pending.title}.</p>{/if}
      </div>
    {:else if c.answer || c.history.length}
      <span class="hint">Answers can repeat what the page says.</span>
    {/if}
  </div>
  <div class="box" class:acting={c.act}>
    <textarea aria-label="Message" placeholder={c.act ? 'What should Claude do in this tab?' : 'Ask about this page'} rows="2" maxlength="2000" spellcheck="true" bind:value={c.draft} onkeydown={keys}></textarea>
    {#if mine}
      <button class="send" aria-label="Stop" title="Stop" onclick={stop}><span class="sq"></span></button>
    {:else}
      <button class="send" aria-label={c.act ? 'Ask Claude to do it' : 'Ask'} title={c.act ? 'Ask Claude to do it' : 'Ask'} disabled={tab === null || task.busy || !c.draft.trim()} onclick={ask}>
        <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><path d="M8 13V3M3.5 7.5 8 3l4.5 4.5" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>
      </button>
    {/if}
  </div>
  <div class="under">
    <label class="mode">
      <input type="checkbox" role="switch" bind:checked={c.act} disabled={mine} />
      <span>Let Claude act</span>
    </label>
    {#if c.act && projects.length}
      <select class="project" aria-label="Project memory" title="Project memory" bind:value={c.project} disabled={mine}>
        <option value="">No project</option>
        {#each projects as p}<option value={p}>{p}</option>{/each}
      </select>
    {/if}
    <span class="hint">{c.act ? 'Uses the browser, files, shell and skills.' : 'Sends this page’s text to Claude.'}</span>
    {#if !mine && (c.history.length || c.question || c.answer || c.note || pending)}
      <button class="new" aria-label="New chat" title="New chat" onclick={() => newChat(owner)}>
        <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><path d="M8 3.5v9M3.5 8h9" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>
      </button>
    {/if}
  </div>
</div>

<style>
  .claude { gap: 8px; }
  .log { flex: 1; min-height: 0; overflow-y: auto; display: flex; flex-direction: column; gap: 12px; padding: 4px 2px 8px; }
  .me { align-self: flex-end; max-width: 85%; padding: 8px 12px; border-radius: 14px; background: var(--field); white-space: pre-wrap; overflow-wrap: anywhere; line-height: 1.45; user-select: text; cursor: text; }
  .reply { white-space: pre-wrap; overflow-wrap: anywhere; line-height: 1.5; user-select: text; cursor: text; padding: 0 2px; }
  .box { flex: none; display: flex; align-items: flex-end; gap: 6px; padding: 6px 6px 6px 10px; border-radius: 12px; background: var(--field); box-shadow: inset 0 0 0 1px var(--hairline); transition: box-shadow 0.15s ease-out; }
  .box:focus-within { box-shadow: inset 0 0 0 1px var(--accent); }
  textarea { flex: 1; min-width: 0; resize: none; font: inherit; color: inherit; padding: 4px 0; border: 0; background: none; outline: none; max-height: 140px; }
  textarea::placeholder { color: var(--text-2); }
  .send { flex: none; width: 26px; height: 26px; display: grid; place-items: center; border-radius: 8px; background: var(--text); color: var(--page); }
  .send:disabled { background: var(--hairline); color: var(--text-2); }
  .send:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .sq { width: 9px; height: 9px; border-radius: 2px; background: currentColor; }
  .under { flex: none; display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 0 4px; min-width: 0; }
  .under .hint { min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .new { flex: none; width: 22px; height: 22px; display: grid; place-items: center; color: var(--text-2); }
  .new:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .mode { flex: none; display: flex; align-items: center; gap: 6px; font-size: 12px; }
  .mode input { appearance: none; position: relative; width: 28px; height: 16px; margin: 0; border-radius: 8px; background: var(--hairline); transition: background-color 0.15s ease-out; }
  .mode input::after { content: ''; position: absolute; left: 2px; top: 2px; width: 12px; height: 12px; border-radius: 6px; background: #fff; box-shadow: 0 1px 2px rgba(0, 0, 0, 0.3); transition: transform 0.15s ease-out; }
  .mode input:checked { background: var(--accent); }
  .mode input:checked::after { transform: translateX(12px); }
  .mode input:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .mode input:disabled { opacity: 0.35; }
  .project { flex: 0 1 auto; min-width: 0; max-width: 40%; height: 20px; font-size: 11px; color: inherit; background: var(--field); border: 1px solid var(--hairline); border-radius: 4px; }
  .project:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .project:disabled { opacity: 0.35; }
  .hint { margin: 0 2px; font-size: 11px; color: var(--text-2); }
  .state { display: flex; align-items: center; gap: 6px; margin: 0 2px; font-size: 12px; color: var(--text-2); min-width: 0; }
  .st { min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .note { margin: 0 2px; font-size: 12px; color: var(--text-2); }
  .busy { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin: 0 2px; font-size: 12px; color: var(--text-2); min-width: 0; }
  .go { flex: none; padding: 2px 8px; border-radius: 6px; font-size: 12px; background: var(--field); box-shadow: inset 0 0 0 1px var(--hairline); }
  .go:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .empty { flex: 1; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 2px; text-align: center; color: var(--text-2); }
  .empty p { margin: 0; }
  .empty .hint { font-size: 12px; }
  .dot { flex: none; width: 6px; height: 6px; border-radius: 3px; background: var(--accent); animation: pulse 1s ease-in-out infinite; }
  .dot.off { animation: none; background: var(--text-2); }
  @keyframes pulse { 50% { opacity: 0.25; } }
  @media (prefers-reduced-motion: reduce) { .dot { animation: none; } }
</style>
