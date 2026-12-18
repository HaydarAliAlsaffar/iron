<script lang="ts">
  // Chrome UI: tab list, address bar, nav buttons. Rust owns all tab state;
  // this view only shows the last snapshot and sends commands.
  // Page titles and URLs are untrusted, so they are only ever shown as text.
  import { invoke } from '@tauri-apps/api/core';
  // Windows: no system title bar; the tab strip carries Iron's own window buttons (Brave layout).
  const WIN = navigator.userAgent.includes('Windows');
  if (WIN) document.documentElement.classList.add('win');
  import { listen } from './events';
  import { onMount, tick, untrack } from 'svelte';
  import { fade, fly, scale, slide } from 'svelte/transition';
  import { quintOut } from 'svelte/easing'; // = cubic-bezier(0.22, 1, 0.36, 1), the smooth-out token
  import HistoryView from './HistoryView.svelte';
  import SyncCheckView from './SyncCheckView.svelte';
  import ClearDataView from './ClearDataView.svelte';
  import PasswordsView from './PasswordsView.svelte';
  import SettingsView from './SettingsView.svelte';
  import FindBar from './FindBar.svelte';
  import BookmarksView from './BookmarksView.svelte';
  import { folderAsk, type FolderInfo } from './util';
  import ClaudePanel from './ClaudePanel.svelte';
  import { task, chats, chat, dropChat, ask as askClaude, stop as stopClaude, sync as syncClaude, leave as leaveClaude } from './claudeTask.svelte';
  import AgentBar, { type Confirm } from './AgentBar.svelte';
  import type { Pair } from './PairBar.svelte';
  import { watchDismiss, type Dismiss } from './dismiss';
  import Home from './Home.svelte';
  import { hostOf } from './util';

  type Tab = { id: number; title: string; url: string; target: string; loaded: boolean; failed: boolean; crashed: boolean; lazy: boolean; home: boolean; mode: string; fav: string; stall: string | null; doc: number; agent: boolean; side: number; zoom: number; asleep: boolean; pinned: boolean; audible: boolean; muted: boolean; reader: number };
  type Suggestion = { kind: 'tab' | 'bookmark' | 'history' | 'search' | 'calc'; url: string; title: string; tab_id: number | null; id: number | null };
  type Bookmark = { id: number; url: string; title: string; folder_id: number | null };
  type Snapshot = { tabs: Tab[]; active: number | null; hidden: number };

  let snap: Snapshot = $state({ tabs: [], active: null, hidden: 0 });
  let addr = $state('');
  let editing = $state(false);
  let error = $state('');
  let suggestions: Suggestion[] = $state([]);
  let sel = $state(-1);
  let bookmarks: Bookmark[] = $state([]);
  // Sidebar: hidden by default. `pane` is the list it shows.
  let sidebar = $state(false);
  let pane = $state<'bookmarks' | 'history' | 'claude' | 'claudeweb' | 'sync' | 'clear' | 'settings' | 'passwords'>('bookmarks');
  // Claude (its toolbar button) and "Sync needs a check" (File > Sync) have no tab in the switch;
  // closing the sidebar ends them.
  const solo = $derived(pane === 'claude' || pane === 'claudeweb' || pane === 'sync' || pane === 'clear' || pane === 'settings' || pane === 'passwords');
  $effect(() => {
    if (!sidebar && solo) pane = 'bookmarks';
  });
  // Find bar (Cmd+F): `findSeq` remounts it so a second Cmd+F selects its text again. `findResult` is an
  // answer to a find the menu ran (Cmd+G). `note` is a short line from Rust (a link refused at the tab cap).
  let findOpen = $state(false);
  let findSeq = $state(0);
  type FindOut = { found: boolean; index: number; total: number };
  let findResult = $state<FindOut | null>(null);
  let findInitial = $state('');
  let note = $state('');
  let noteTimer: ReturnType<typeof setTimeout> | undefined;
  // Tabs offered by the "Restore tabs" bar (0: no bar).
  let offer = $state(0);
  // The agent confirm Rust is waiting on (the oldest one), or null. At least three slim rows.
  let confirm: Confirm | null = $state(null);
  let confirmSeq = 0; // the newest agent-confirm emit taken
  let agentRows = $state(3);
  // The password helper's pairing code bar (Rust shows it while macOS shows a code), or null.
  let pair: Pair | null = $state(null);
  let pairSeq = 0;
  // Passwords (Phase 5 step 4): the key button's dot (a paired helper runs), the picker Rust opens
  // when a site has several logins (Rust keeps the names; the chrome sends back only an index), and
  // the last fill note (Iron's own sentences).
  let pwPaired = $state(false);
  type PwPick = { id: number; host: string; names: string[] };
  let pwPick: PwPick | null = $state(null);
  let pwPickSeq = 0;
  let pwNote = $state('');
  // Phase 6 step 2: Iron's Save bar after a login was submitted (Rust holds the login; the chrome
  // only shows the host or name and sends back the bar's id).
  type PwSave = { id: number; tab: number; host: string; update: boolean; name: string };
  let pwSave: PwSave | null = $state(null);
  let pwSaveSeq = 0;
  // Popovers hang from a toolbar button and are drawn by the popover webview (Overlay.svelte, placed
  // by overlay.rs), so they float over the page and the page does not move. Rust-driven password ones (pairing code, login picker, fill
  // note) hang from the key and win; Ali's own (rule log from the shield menu, downloads) come after.
  type PopKind = 'pair' | 'pick' | 'save' | 'note' | 'rulelog' | 'downloads' | 'siteinfo' | 'qr' | 'bookmark';
  let userPop = $state<PopKind | null>(null);
  const popKind = $derived<PopKind | null>(pair ? 'pair' : pwPick ? 'pick' : pwSave ? 'save' : pwNote ? 'note' : userPop);
  let shieldBtn: HTMLElement | undefined = $state();
  let keyBtn: HTMLElement | undefined = $state();
  let dlBtn: HTMLElement | undefined = $state();
  let infoBtn: HTMLElement | undefined = $state();
  let starBtn: HTMLElement | undefined = $state();
  // Running downloads' bytes (Rust sends them with downloads-changed, about 4 times a second at most).
  type DlProgress = { id: number; done: number; total: number };
  let dlProg: DlProgress[] = $state([]);
  // The ring's filled part, 0 to 1, or null when a size is not known yet (a spinning part ring then).
  const dlFrac = $derived.by(() => {
    if (!dlProg.length || dlProg.some((p) => p.total <= 0)) return null;
    const total = dlProg.reduce((n, p) => n + p.total, 0);
    return Math.min(1, dlProg.reduce((n, p) => n + p.done, 0) / total);
  });
  // Set when the database could not be opened: history and bookmarks are not saved.
  let storageError = $state('');
  let suggestSeq = 0;
  // Never decided about Google suggestions, and what is typed is plain search words: show the one-line question.
  let webAsk = $state(false);
  let webChosen = false;
  // A tab switch ends whatever was being typed: older answers, local or web, must not show in the new tab.
  let lastActive: number | null = null;
  $effect(() => {
    const a = snap.active;
    if (a === lastActive) return;
    lastActive = a;
    suggestions = [];
    sel = -1;
    dropWeb();
  });

  // Sizes in px. Rust places the tab webviews from these (left and top inset).
  const ROW = 36; // suggestion row
  const POP_PAD = 8; // popover padding, top and bottom together
  const TABSTRIP = 38; // row 1: tabs, next to the traffic lights
  const TOOLBAR = 44; // row 2: nav, address, sidebar
  const SLIM = 28; // one slim bar under the tab bar
  const BMBAR = 28; // the bookmarks bar, between the toolbar and the slim bars
  const SIDEBAR_W = 240;
  // Windows: the Claude sidebar is claude.ai itself (Rust's claudeweb.rs), which needs more room.
  const CLAUDE_WEB_W = 420;
  const POP_TOP = 79; // popover starts just under the address field (38 + 6 + 32 + 3)
  // Short animations; off when the system asks for less motion (CSS is handled in app.css).
  // Motion tokens (transitions.dev scale): opens are slower than closes, tab add/remove is symmetric.
  const still = typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;
  const T = (ms: number) => (still ? 0 : ms);
  const marked = $derived(bookmarks.find((b) => b.url === (snap.tabs.find((t) => t.id === snap.active)?.url ?? '\0')));

  const popAnchor = $derived(popKind === 'rulelog' ? shieldBtn : popKind === 'downloads' ? dlBtn : popKind === 'siteinfo' || popKind === 'qr' ? infoBtn : popKind === 'bookmark' ? starBtn : keyBtn);
  const current = $derived(snap.tabs.find((t) => t.id === snap.active));
  const zoomPct = $derived(Math.round((current?.zoom ?? 1) * 100));
  const loading = $derived(!!current && !current.loaded && !current.lazy && !current.failed);
  const shown = $derived(current?.url ? hostOf(current.url) : '');
  const insecure = $derived(current?.url.startsWith('http:') ?? false);
  const secure = $derived(current?.url.startsWith('https:') ?? false);

  // Shield: how much blocking this site gets. Rust keeps the setting and sends the mode in the
  // tab snapshot. The menu is a native one (Rust), so it floats over the page.
  // Not a mode: why there is no protection right now.
  const NO_SHIELD: Record<string, string> = {
    loading: 'Protection loading',
    failed: 'Protection off: lists failed',
    unavailable: 'Not available on Windows yet',
  };
  const siteHost = $derived.by(() => {
    try {
      const u = new URL(current?.url ?? '');
      return u.protocol === 'http:' || u.protocol === 'https:' ? u.hostname : '';
    } catch {
      return '';
    }
  });
  const siteMode = $derived(current?.mode ?? 'full');
  function shieldMenu(e: MouseEvent) {
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    call('shield_menu', { x: r.left, y: r.bottom + 4 });
  }
  // The key menu is native (Rust): only a click on its Fill Password item starts a fill.
  function keyMenu(e: MouseEvent) {
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    call('pw_menu', { x: r.left, y: r.bottom + 4 });
  }
  function cancelPick() {
    if (pwPick) call('pw_pick_cancel', { id: pwPick.id });
  }

  // Your typed text stays while the address bar has focus, even when the page changes
  // its URL. Editing ends on a tab switch, or on the next URL change after you press
  // Enter (or when the bar has lost focus).
  let shownTab: number | null = null;
  let shownUrl = '';
  let focused = $state(false);
  let justFocused = false; // the mouse press that is giving the bar focus
  let submitted = false;
  let input: HTMLInputElement | undefined;
  $effect(() => {
    const url = current?.url ?? '';
    if (snap.active !== shownTab) {
      shownTab = snap.active;
      shownUrl = url;
      editing = false;
      submitted = false;
    } else if (url !== shownUrl) {
      shownUrl = url;
      if (submitted || !focused) {
        editing = false;
        submitted = false;
      }
    }
    if (!editing) addr = url;
  });

  // Site icons: Rust names the host (`fav`), the picture is asked for once per host. Only hosts that an
  // open tab uses are kept: a host nobody shows is dropped, so a page cannot fill this with pictures.
  let icons = $state<Record<string, string>>({});
  const askedIcons = new Set<string>();
  $effect(() => {
    const live = new Set(snap.tabs.map((t) => t.fav).filter(Boolean));
    // The bar's icons too (the first 40 only: the row clips the rest).
    if (bmOn) for (const b of bookmarks.slice(0, 40)) live.add(hostOf(b.url));
    for (const host of askedIcons) {
      if (!live.has(host)) {
        askedIcons.delete(host);
        delete icons[host];
      }
    }
    for (const host of live) {
      if (askedIcons.has(host)) continue;
      askedIcons.add(host);
      invoke<string | null>('favicon', { host }).then((u) => { if (u && askedIcons.has(host)) icons[host] = u; }, () => {});
    }
  });

  // Drag a tab chip to reorder: the drop sends the place it landed on.
  let dragId = $state<number | null>(null);
  let overId = $state<number | null>(null);
  function dropOn(i: number) {
    if (dragId !== null) call('move_tab', { id: dragId, index: i });
    dragId = overId = null;
    stopDragScroll();
  }

  // Tab search (Cmd+Shift+A): a list of the open tabs under the toolbar. Type to narrow it, Enter shows
  // the chosen tab, Esc or a click elsewhere closes it. It reads the tab list the chrome already has.
  const SEARCH_ROWS = 8;
  const SEARCH_INPUT = 44; // the search box above the rows
  let searchOpen = $state(false);
  let searchText = $state('');
  let searchSel = $state(0);
  let searchInput: HTMLInputElement | undefined = $state();
  const searchHits = $derived.by(() => {
    const words = searchText.toLowerCase().split(/\s+/).filter(Boolean);
    return snap.tabs.filter((t) => words.every((w) => `${t.title} ${t.url}`.toLowerCase().includes(w))).slice(0, SEARCH_ROWS);
  });
  const searchH = $derived(searchOpen ? SEARCH_INPUT + Math.max(searchHits.length, 1) * ROW + POP_PAD : 0);
  async function showSearch() {
    searchText = '';
    searchSel = 0;
    searchOpen = true;
    await tick();
    searchInput?.focus();
  }
  function closeSearch() {
    searchOpen = false;
    input?.blur();
  }
  function searchPick(id: number) {
    searchOpen = false;
    call('switch_tab', { id });
  }
  function searchKeys(e: KeyboardEvent) {
    const n = searchHits.length;
    if (e.key === 'Escape') {
      e.preventDefault();
      closeSearch();
    } else if (e.key === 'Enter') {
      e.preventDefault();
      if (searchHits[searchSel]) searchPick(searchHits[searchSel].id);
    } else if ((e.key === 'ArrowDown' || e.key === 'ArrowUp') && n) {
      e.preventDefault();
      searchSel = (searchSel + (e.key === 'ArrowDown' ? 1 : n - 1)) % n;
    }
  }

  async function call(cmd: string, args: Record<string, unknown> = {}) {
    try {
      error = '';
      await invoke(cmd, args);
    } catch (e) {
      error = String(e);
    }
  }

  // `kind` is only for the history record: nothing given means typed.
  function open(url: string, kind?: 'link' | 'bookmark') {
    if (snap.active === null) call('new_tab', { url });
    else call('navigate', { id: snap.active, input: url, kind });
  }

  // The list is closed or the text is gone: an answer still on its way is dropped here, and in Rust (an empty ask).
  function dropWeb() {
    suggestSeq++;
    webAsk = false;
    invoke('web_suggest', { query: '' }).catch(() => {});
  }

  async function webChoice(on: boolean) {
    webChosen = true; // the saved choice is final: no older answer may bring the question back
    dropWeb();
    try {
      await invoke('web_suggest_setting', { choice: on });
    } catch {}
    input?.focus();
  }

  // A short line under the address bar, gone after 5 seconds.
  function say(text: string) {
    note = text;
    clearTimeout(noteTimer);
    noteTimer = setTimeout(() => (note = ''), 5000);
  }

  function pick(s: Suggestion) {
    dropWeb();
    suggestions = [];
    sel = -1;
    // The calculator row copies its answer; nothing is opened.
    if (s.kind === 'calc') {
      invoke<string>('copy_calc', { query: s.url }).then((r) => say(`Copied ${r}`), () => say('Could not copy the answer.'));
      return;
    }
    submitted = true;
    if (s.kind === 'tab' && s.tab_id !== null) call('switch_tab', { id: s.tab_id });
    else open(s.url);
  }

  function submit(e: SubmitEvent) {
    e.preventDefault();
    if (sel >= 0 && suggestions[sel]) return pick(suggestions[sel]);
    dropWeb();
    suggestions = [];
    submitted = true;
    open(addr);
  }

  // Inline fill: the host (or address, after a "/") from history shows after the caret, selected.
  // Not after a delete, while composing IME text, or when the caret is not at the end. The text is
  // history data: it only goes into the input's value, never into HTML.
  async function fill(query: string, mine: number) {
    try {
      const f = await invoke<string | null>('autofill', { typed: query });
      if (!f || mine !== suggestSeq || addr !== query || !input || input.selectionStart !== query.length) return;
      addr = f;
      await tick();
      input.setSelectionRange(query.length, f.length);
    } catch {}
  }

  // Search suggestions from the engine (Rust decides if the text may be sent, waits 150 ms, drops stale
  // answers). They go under the local rows; a late answer for an older query is ignored here too.
  async function webRows(query: string, mine: number, tab: number | null) {
    try {
      const a = await invoke<{ rows: Suggestion[]; ask: boolean }>('web_suggest', { query, tab });
      if (mine !== suggestSeq || snap.active !== tab) return;
      webAsk = a.ask && !webChosen;
      const have = new Set(suggestions.map((x) => x.url));
      const extra = a.rows.filter((x) => !have.has(x.url));
      if (extra.length) suggestions = [...suggestions, ...extra];
    } catch {}
  }

  async function typed(e: Event) {
    editing = true;
    const query = addr.trim();
    const mine = ++suggestSeq;
    const tab = snap.active; // the tab this text belongs to, taken before any await
    if (!query) {
      suggestions = [];
      dropWeb();
      return;
    }
    const ie = e as InputEvent;
    if (addr === query && !ie.isComposing && !ie.inputType?.startsWith('delete')) fill(query, mine);
    try {
      const r = await invoke<Suggestion[]>('suggest', { query });
      if (mine === suggestSeq && snap.active === tab) {
        suggestions = r;
        sel = -1;
        webRows(query, mine, tab);
      }
    } catch {
      if (mine === suggestSeq) suggestions = [];
    }
  }

  // Cmd+Enter: a plain word gets www. and .com. Anything else stays as typed.
  function dotCom(t: string) {
    return /^[A-Za-z0-9-]+$/.test(t) ? `www.${t}.com` : t;
  }

  // Shift+Delete on a history suggestion: forget that page, drop the row.
  async function forget(s: Suggestion | undefined) {
    if (!s || s.kind !== 'history' || s.id === null) return;
    const list = suggestions;
    try {
      error = '';
      // The address goes too: Rust deletes only a row that still has this id and address.
      await invoke('delete_history', { id: s.id, url: s.url });
      if (suggestions !== list) return; // the list changed while we waited: leave it
      suggestions = list.filter((x) => x !== s);
      sel = Math.min(sel, suggestions.length - 1);
    } catch (e) {
      error = String(e);
    }
  }

  function keys(e: KeyboardEvent) {
    if (e.key === 'Enter' && (e.metaKey || e.altKey) && !e.isComposing) {
      // Cmd+Enter adds .com, Alt+Enter opens in a new tab. A highlighted suggestion keeps its own address.
      e.preventDefault();
      const text = sel >= 0 && suggestions[sel] && suggestions[sel].kind !== 'calc' ? suggestions[sel].url : e.metaKey ? dotCom(addr.trim()) : addr;
      suggestions = [];
      dropWeb();
      sel = -1;
      if (e.altKey) {
        editing = false;
        addr = current?.url ?? '';
        call('new_tab', { url: text });
      } else {
        submitted = true;
        open(text);
      }
      return;
    }
    if ((e.key === 'Delete' || e.key === 'Backspace') && e.shiftKey && sel >= 0 && suggestions[sel]?.kind === 'history') {
      e.preventDefault();
      forget(suggestions[sel]);
      return;
    }
    if (e.key === 'Escape') {
      if (loading && !suggestions.length) nav('stop_load'); // a first Esc closes the list; with none open it stops the load
      editing = false;
      addr = current?.url ?? '';
      suggestions = [];
      dropWeb();
    } else if ((e.key === 'ArrowDown' || e.key === 'ArrowUp') && suggestions.length) {
      e.preventDefault();
      const n = suggestions.length;
      sel = e.key === 'ArrowDown' ? (sel + 1) % n : (sel - 1 + n) % n;
    }
  }

  async function loadBookmarks() {
    try {
      bookmarks = await invoke<Bookmark[]>('list_bookmarks');
      folders = await invoke<FolderInfo[]>('list_bookmark_folders');
    } catch (e) {
      error = String(e);
    }
  }

  async function toggleBookmark() {
    if (!current?.url) return;
    if (userPop === 'bookmark') return void (userPop = null);
    // First click adds and opens the card; a click on a marked star opens it (Rename, Remove).
    if (!marked) await call('add_bookmark', { url: current.url, title: current.title });
    await loadBookmarks();
    userPop = 'bookmark';
  }

  // The bar goes away only after the command worked. An error stays on screen.
  async function resolveOffer(cmd: 'restore_session' | 'dismiss_session') {
    try {
      error = '';
      await invoke(cmd);
      offer = 0;
    } catch (e) {
      error = String(e);
    }
  }

  // `text` is the page's selection from Cmd+E (empty for Cmd+F).
  function showFind(text = '') {
    findInitial = text;
    findOpen = true;
    findSeq++;
    findResult = null;
  }
  // Escape or Done: Rust clears the highlight and gives the keyboard back to the page.
  function closeFind() {
    findOpen = false;
    invoke('find_close').catch(() => {});
  }

  function openPane(p: typeof pane) {
    if (sidebar && pane === p) sidebar = false;
    else {
      if (p === 'claude' && owner !== null) chat(owner);
      sidebar = true;
      pane = p;
    }
  }

  // The Claude sidebar belongs to a tab, like Claude in Chrome (01/12/26). `owner` is the tab whose
  // sidebar the active tab shows: itself, or for a tab Claude opened in a job, the tab the job was
  // asked from (Rust's `side`). `claudeOpen` holds the owners whose Claude sidebar is open. Another
  // tab hides it; coming back shows it with its chat. Bookmarks and History stay window-wide.
  const owner = $derived(current ? current.side || current.id : null);
  const claudeOpen: Record<number, true> = {};
  let lastOwner: number | null | undefined;
  // Bookmarks or History, when a tab's Claude sidebar took its place: it comes back in tabs without one.
  let windowPane: 'bookmarks' | 'history' | null = null;
  $effect(() => {
    const o = owner;
    const on = sidebar && pane === 'claude';
    untrack(() => {
      if (o !== lastOwner) {
        lastOwner = o;
        if (o !== null && claudeOpen[o]) {
          if (sidebar && (pane === 'bookmarks' || pane === 'history')) windowPane = pane;
          chat(o);
          sidebar = true;
          pane = 'claude';
        } else if (on && windowPane) {
          pane = windowPane;
          windowPane = null;
        } else if (on) sidebar = false;
      } else if (o !== null && on && !claudeOpen[o]) {
        // Ali opened it here: Let Claude act starts off each time.
        chat(o).act = false;
        claudeOpen[o] = true;
      } else if (o !== null && !on) {
        delete claudeOpen[o];
        windowPane = null;
      }
    });
  });
  // A closed tab's sidebar and chat go with it (Rust ends its job the way Stop does).
  let lastIds: number[] = [];
  $effect(() => {
    const ids = snap.tabs.map((t) => t.id);
    untrack(() => {
      for (const id of lastIds) {
        if (!ids.includes(id)) {
          delete claudeOpen[id];
          dropChat(id);
        }
      }
      lastIds = ids;
    });
  });
  // The pill or the busy notice: show the running job's sidebar, in its own tab.
  function showTask() {
    const o = task.owner;
    if (o === null || o === owner || !snap.tabs.some((t) => t.id === o)) {
      if (owner !== null) chat(owner);
      sidebar = true;
      pane = 'claude';
      return;
    }
    chat(o);
    claudeOpen[o] = true;
    call('switch_tab', { id: o });
  }

  // Tabs sit over the chrome, so Rust gets the insets (sidebar, bars) and makes room
  // for the suggestion list.
  // The "Video stuck?" bar (Rust sets `stall` on the tab; it is the page's report, so the bar only asks).
  const stuck = $derived(!!current?.stall && !current.home);
  const slim = $derived((confirm ? agentRows : 0) + (storageError ? 1 : 0) + (offer > 0 ? 1 : 0) + (stuck ? 1 : 0) + (findOpen ? 1 : 0) + (note ? 1 : 0) + (error ? 1 : 0));
  // The bookmarks bar (View > Always Show Bookmarks Bar). Rust keeps the choice and says when it changes.
  let bmOn = $state(false);
  // Let Claude Act Without Asking (Agent menu, Touch ID). Shown only: nothing here can change it.
  let free = $state(false);
  let bmEdit = $state<number | null>(null); // the bookmark being renamed in the bar
  let bmRow = $state<HTMLElement>();
  let folders: FolderInfo[] = $state([]);
  let bmFEdit = $state<number | null>(null); // the bar folder being renamed
  let bmFDel = $state<FolderInfo | null>(null); // the folder Delete is asking about
  // The bar: top-level folders by name, then the top-level bookmarks in their order. The star uses the full list.
  const barFolders = $derived(folders.filter((f) => f.parent_id === null).sort((a, b) => a.name.localeCompare(b.name)));
  const barMarks = $derived(bookmarks.filter((b) => b.folder_id === null));
  let bmMore = $state(false); // some bookmarks do not fit: ">>" opens the Bookmarks pane
  const topInset = $derived(TABSTRIP + TOOLBAR + (bmOn ? BMBAR : 0) + slim * SLIM);
  $effect(() => {
    bookmarks;
    folders;
    winW;
    bmOn;
    tick().then(() => (bmMore = !!bmRow && bmRow.scrollWidth > bmRow.clientWidth));
  });
  function bmClick(e: MouseEvent, id: number, url: string) {
    if (e.metaKey || e.ctrlKey) call('open_bookmark_tab', { id, url });
    else open(url, 'bookmark');
  }
  // A click opens the folder's native dropdown under it; a right-click opens Rename and Delete.
  function bmFolder(e: MouseEvent, f: FolderInfo, ctx: boolean) {
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    call(ctx ? 'bookmark_folder_ctx' : 'bookmark_folder_menu', { id: f.id, name: f.name, x: ctx ? e.clientX : r.left, y: ctx ? e.clientY : r.bottom });
  }
  async function bmFRename(f: FolderInfo, name: string) {
    bmFEdit = null;
    await call('rename_bookmark_folder', { id: f.id, oldName: f.name, name });
    await loadBookmarks();
  }
  // An empty folder goes at once; one with something in it asks first (Cancel has the focus).
  async function bmFDelete(f: FolderInfo, sure: boolean) {
    if (!sure && f.bookmarks + f.folders > 0) return void (bmFDel = f);
    bmFDel = null;
    await call('delete_bookmark_folder', { id: f.id, name: f.name, digest: f.digest });
    await loadBookmarks();
  }
  async function bmRename(id: number, url: string, title: string) {
    bmEdit = null;
    await call('bookmark_rename', { id, url, title });
  }
  const sideW = $derived(WIN && pane === 'claudeweb' ? CLAUDE_WEB_W : SIDEBAR_W);
  const leftInset = $derived(sidebar ? sideW : 0);
  // Windows: Rust docks the claude.ai view over this box, and hides it when the box goes.
  let cwBox = $state<HTMLElement>();
  $effect(() => {
    const el = sidebar && pane === 'claudeweb' ? cwBox : undefined;
    if (!WIN) return;
    if (!el) {
      call('claude_web', { show: false, x: 0, y: 0, w: 0, h: 0 });
      return;
    }
    let timer = 0;
    const put = () => {
      const r = el.getBoundingClientRect();
      if (r.width > 0 && r.height > 0) call('claude_web', { show: true, x: r.left, y: r.top, w: r.width, h: r.height });
    };
    const ro = new ResizeObserver(put);
    ro.observe(el);
    // After the slide-in ends, place it where the box came to rest.
    timer = window.setTimeout(put, 260);
    return () => {
      ro.disconnect();
      clearTimeout(timer);
    };
  });
  const popH = $derived(suggestions.length || webAsk ? (suggestions.length + (webAsk ? 1 : 0)) * ROW + POP_PAD : 0);
  // Room for the suggestion list (the page is pushed down; popovers float and need none).
  // Whole pixels: set_overlay takes a u32.
  const overlay = $derived(Math.ceil(Math.max(0, popH ? POP_TOP + popH - topInset : 0, searchH ? POP_TOP + searchH - topInset : 0)));
  // Ali's panels (rule log, downloads) are about the page they were opened on: another tab, or any new
  // document or address in this one (a navigation or a commit), closes them. The password popovers keep
  // their own rules.
  // (A $derived only changes when its value does; every snapshot replaces `snap`, so reading it directly would fire on each one.)
  const activeId = $derived(snap.active);
  const pageKey = $derived(`${snap.active}|${current?.doc ?? 0}|${current?.url ?? ''}`);
  $effect(() => {
    pageKey;
    userPop = null;
  });
  // The save bar closes here at once (Rust may already have closed it: its answer is then an error
  // with nothing left to show).
  function dropSave() {
    if (!pwSave) return;
    const id = pwSave.id;
    pwSave = null;
    invoke('pw_save_no', { id }).catch(() => {});
  }
  // The save bar belongs to its tab: a switch to another tab is Not now.
  $effect(() => {
    const a = activeId;
    untrack(() => pwSave && pwSave.tab !== a && dropSave());
  });
  function closePop() {
    if (popKind === 'pick') cancelPick();
    else if (popKind === 'save' && pwSave) dropSave();
    else if (popKind === 'note') pwNote = '';
    else userPop = null;
  }
  $effect(() => {
    invoke('set_overlay', { px: overlay, left: leftInset, top: topInset }).catch((e) => (error = String(e)));
  });

  // Where the popover goes and what it shows: sent to the popover webview whenever any of it changes.
  const POP_W = 300; // Popover.svelte's width
  const POP_SIDE = 8; // the popover stays this far inside the window
  const POP_GAP = 14; // the button sits mid-toolbar: this puts the arrow tip on the toolbar's lower edge
  let winW = $state(innerWidth);

  // Many tabs: the strip scrolls sideways (wheel, trackpad), pinned tabs stay at the left edge, and the
  // active tab is brought into view when it changes. Runs on a switch or a new tab, never per frame.
  const STRIP_LEFT = 78; // the strip's left padding (room for the window buttons)
  const PIN_W = 36; // a pinned tab (34 px) and the gap; its sticky `left` counts from the strip's padding edge (measured), so 0 is already clear of the 78 px window buttons
  const STRIP_RIGHT = 44; // keeps the active tab clear of the new tab button
  let strip: HTMLElement | undefined = $state();
  function revealActive() {
    const el = strip?.querySelector<HTMLElement>('.tab.active');
    if (!strip || !el || el.classList.contains('pinned')) return;
    const left = el.offsetLeft;
    const right = left + el.offsetWidth;
    const pinnedEdge = STRIP_LEFT + snap.tabs.filter((t) => t.pinned).length * PIN_W;
    if (left - strip.scrollLeft < pinnedEdge) strip.scrollLeft = left - pinnedEdge;
    else if (right - strip.scrollLeft > strip.clientWidth - STRIP_RIGHT) strip.scrollLeft = right - strip.clientWidth + STRIP_RIGHT;
  }
  // Deriveds only change when the value does, so the effect below ignores snapshots that change neither.
  const stripActive = $derived(snap.active);
  const tabCount = $derived(snap.tabs.length);
  let stripTouched = false; // Ali scrolled the strip himself since the last reveal
  $effect(() => {
    const id = stripActive;
    const n = tabCount;
    if (id === null || !strip || n === 0) return;
    stripTouched = false;
    // A new tab slides in over 250 ms: look again when it has its full width, unless Ali has scrolled since.
    const t = setTimeout(() => { if (!stripTouched) revealActive(); }, T(260) + 20);
    queueMicrotask(revealActive);
    return () => clearTimeout(t);
  });
  // Dragging a tab near either edge of the strip scrolls it. One step runs at once on the edge `dragover`
  // (the first one, so a hidden window can be checked), then a frame loop goes on while the pointer stays in the zone.
  // The loop exists only during a drag. The left zone starts after the pinned group, which is sticky.
  const DRAG_EDGE = 56; // how deep into the strip the zone reaches, in px
  const DRAG_MAX = 16; // px per frame at the very edge
  let dragX = 0;
  let dragAt = 0; // when the last dragover arrived: the loop stops by itself if they stop (the pointer left the window)
  let dragFrame = 0;
  function dragStep(): boolean {
    if (!strip || dragId === null || performance.now() - dragAt > 800) return false;
    const x = dragX - strip.getBoundingClientRect().left;
    const pinnedEdge = STRIP_LEFT + snap.tabs.filter((t) => t.pinned).length * PIN_W;
    const left = pinnedEdge + DRAG_EDGE;
    const right = strip.clientWidth - STRIP_RIGHT - DRAG_EDGE;
    let d = 0;
    if (x >= pinnedEdge && x < left) d = -DRAG_MAX * (1 - (x - pinnedEdge) / DRAG_EDGE);
    else if (x > right && x <= strip.clientWidth) d = DRAG_MAX * Math.min(1, (x - right) / DRAG_EDGE);
    if (!d) return false;
    stripTouched = true; // the late reveal must not pull the strip back
    strip.scrollLeft += d;
    return true;
  }
  function dragLoop() {
    dragFrame = 0;
    if (dragStep()) dragFrame = requestAnimationFrame(dragLoop);
  }
  function stripDragOver(e: DragEvent) {
    if (dragId === null) return;
    dragX = e.clientX;
    dragAt = performance.now();
    if (!dragFrame && dragStep()) dragFrame = requestAnimationFrame(dragLoop);
  }
  // WebKit may leave relatedTarget empty, so the pointer's place decides: a move from one tab to the next stays inside.
  function stripDragLeave(e: DragEvent) {
    const r = strip?.getBoundingClientRect();
    if (!r || e.clientX < r.left || e.clientX >= r.right || e.clientY < r.top || e.clientY >= r.bottom) stopDragScroll();
  }
  function stopDragScroll() {
    dragX = -1e9;
    if (dragFrame) cancelAnimationFrame(dragFrame);
    dragFrame = 0;
  }
  // A mouse wheel turns sideways on the strip; a trackpad already scrolls it. Either one cancels the late reveal.
  function stripWheel(e: WheelEvent) {
    stripTouched = true;
    if (strip && Math.abs(e.deltaY) > Math.abs(e.deltaX)) strip.scrollLeft += e.deltaY;
  }
  let popOpen = false;
  let popGen = 0; // the opening Rust numbered last for this popover
  const dismiss = $derived<Dismiss>(popKind === 'pair' ? 'none' : popKind === 'pick' || popKind === 'save' ? 'chrome' : 'all');
  $effect(() => {
    if (!popKind) {
      if (popOpen) invoke('overlay_hide').catch((e) => (error = String(e)));
      popOpen = false;
      return;
    }
    const r = popAnchor?.getBoundingClientRect();
    if (!r) return;
    const cx = r.left + r.width / 2;
    const left = Math.max(POP_SIDE, Math.min(cx - POP_W / 2, winW - POP_W - POP_SIDE));
    const spec = { kind: popKind, left, top: r.bottom + POP_GAP, arrow: Math.max(16, Math.min(cx - left, POP_W - 16)), tab: activeId, pair: $state.snapshot(pair), pick: $state.snapshot(pwPick), save: $state.snapshot(pwSave), note: pwNote || null };
    popOpen = true;
    invoke<number>('overlay_show', { spec }).then((g) => (popGen = g), (e) => (error = String(e)));
  });
  // Escape, or a press in the chrome outside the button, closes it (the popover webview does the same inside itself).
  function popClosed(viaKey: boolean) {
    closePop();
    if (viaKey) popAnchor?.focus();
  }
  $effect(() => (popKind ? watchDismiss(dismiss, (t) => !!popAnchor?.contains(t), popClosed) : undefined));

  // The page Claude's answer belongs to changed (tab, address or document): drop the answer, also
  // while the pane is closed.
  $effect(() => {
    const [t, u, d] = [current ? snap.active : null, current?.url ?? '', current?.doc ?? 0];
    untrack(() => leaveClaude(t, u, d));
  });

  function nav(cmd: 'go_back' | 'go_forward' | 'reload' | 'stop_load') {
    if (snap.active !== null && !current?.home) call(cmd, { id: snap.active });
  }

  onMount(() => {
    const off = listen<Snapshot>('tabs-changed', (e) => (snap = e.payload));
    const offFocus = listen('focus-address', () => {
      input?.focus();
      input?.select();
    });
    const offOffer = listen<number>('session-offer', (e) => (offer = e.payload));
    const offDownloads = listen('show-downloads', () => (userPop = 'downloads'));
    const offQr = listen('show-qr', () => (userPop = 'qr'));
    const offDlProg = listen<{ progress?: DlProgress[] } | null>('downloads-changed', (e) => (dlProg = e.payload?.progress ?? []));
    // Menu shortcuts (Rust sends them): the chrome owns the star, the sidebar and the find bar.
    const offFind = listen<string>('show-find', (e) => showFind(e.payload));
    const offSearch = listen('show-tab-search', showSearch);
    const offFound = listen<FindOut>('find-result', (e) => (findResult = e.payload));
    const offStar = listen('toggle-bookmark', toggleBookmark);
    const offMarks = listen('bookmarks-changed', loadBookmarks);
    const offBmBar = listen<boolean>('bmbar-changed', (e) => (bmOn = e.payload));
    const offBmEdit = listen<number>('bookmark-edit', (e) => (bmEdit = e.payload));
    const offFolderAct = listen<{ id: number; action: string }>('bookmark-folder-act', (e) => {
      const f = folders.find((x) => x.id === e.payload.id);
      if (!f) return;
      if (e.payload.action === 'rename') bmFEdit = f.id;
      else bmFDelete(f, false);
    });
    const offBmOpen = listen<string>('bookmark-open', (e) => open(e.payload));
    const offBmPane = listen('bookmarks-pane', () => {
      if (!(sidebar && pane === 'bookmarks')) openPane('bookmarks');
    });
    const offFree = listen<boolean>('free-changed', (e) => (free = e.payload));
    invoke<{ bmbar: boolean; free: boolean }>('get_settings').then((s) => ((bmOn = s.bmbar), (free = s.free)), () => {});
    const offHistory = listen('show-history', () => openPane('history'));
    const offPasswords = listen('show-passwords', () => openPane('passwords'));
    const offSidebar = listen('toggle-sidebar', () => (sidebar = !sidebar));
    // View > Translate Page: Rust sends the fixed question. It goes through the same ask as the Ask button, so the page text stays in Rust's page part.
    const offTranslate = listen<string>('translate-page', (e) => {
      if (!current || snap.active === null || owner === null || task.busy) return;
      chat(owner);
      sidebar = true;
      pane = 'claude';
      askClaude({ tab: snap.active, owner, url: current.url, doc: current.doc, title: current.title || shown, question: e.payload, act: false, carry: false });
    });
    const offClear = listen('show-clear', () => {
      sidebar = true;
      pane = 'clear';
    });
    const offSettings = listen('show-settings', () => {
      sidebar = true;
      pane = 'settings';
    });
    const offSync = listen('show-sync-check', () => {
      sidebar = true;
      pane = 'sync';
    });
    const offNote = listen<string>('note', (e) => say(e.payload));
    // Every emit is numbered; one that arrives after a newer one is dropped, so an older question
    // never replaces the one Rust bound the buttons to.
    const offConfirm = listen<{ seq: number; confirm: Omit<Confirm, 'seq'> | null }>('agent-confirm', (e) => {
      if (e.payload.seq <= confirmSeq) return;
      confirmSeq = e.payload.seq;
      confirm = e.payload.confirm ? { ...e.payload.confirm, seq: e.payload.seq } : null;
    });
    const offPair = listen<{ seq: number; pair: { id: number; text: string } | null }>('pw-pair', (e) => {
      if (e.payload.seq <= pairSeq) return;
      pairSeq = e.payload.seq;
      pair = e.payload.pair ? { ...e.payload.pair, seq: e.payload.seq } : null;
    });
    const offPaired = listen<boolean>('pw-paired', (e) => (pwPaired = e.payload));
    const offPick = listen<{ seq: number; pick: PwPick | null }>('pw-pick', (e) => {
      if (e.payload.seq <= pwPickSeq) return;
      pwPickSeq = e.payload.seq;
      pwPick = e.payload.pick;
    });
    const offPwNote = listen<string>('pw-note', (e) => (pwNote = e.payload));
    const offSave = listen<{ seq: number; save: PwSave | null }>('pw-save', (e) => {
      if (e.payload.seq <= pwSaveSeq) return;
      pwSaveSeq = e.payload.seq;
      pwSave = e.payload.save;
    });
    invoke<boolean>('pw_status').then((p) => (pwPaired = p), () => {});
    const offLog = listen('show-rulelog', () => (userPop = 'rulelog'));
    // A close for an older opening than the one now open is stale.
    const offOverlay = listen<{ refocus: boolean; gen: number }>('overlay-close', (e) => e.payload.gen >= popGen && popClosed(e.payload.refocus));
    syncClaude();
    // Back in the window: ask again (a reload or a long pause may have missed an end).
    window.addEventListener('focus', syncClaude);
    invoke<number>('session_offer').then((n) => (offer = n), () => {});
    invoke<string | null>('storage_status').then((m) => (storageError = m ?? ''), () => {});
    loadBookmarks();
    invoke<Snapshot>('list_tabs').then((s) => (snap = s), (e) => (error = String(e)));
    return () => {
      window.removeEventListener('focus', syncClaude);
      off.then((f) => f());
      offFocus.then((f) => f());
      offOffer.then((f) => f());
      offDownloads.then((f) => f());
      offQr.then((f) => f());
      offDlProg.then((f) => f());
      offLog.then((f) => f());
      offOverlay.then((f) => f());
      offConfirm.then((f) => f());
      offPair.then((f) => f());
      offPaired.then((f) => f());
      offPick.then((f) => f());
      offPwNote.then((f) => f());
      offFind.then((f) => f());
      offSearch.then((f) => f());
      offFound.then((f) => f());
      offStar.then((f) => f());
      offMarks.then((f) => f());
      offBmBar.then((f) => f());
      offFree.then((f) => f());
      offFolderAct.then((f) => f());
      offBmOpen.then((f) => f());
      offBmPane.then((f) => f());
      offBmEdit.then((f) => f());
      offHistory.then((f) => f());
      offPasswords.then((f) => f());
      offSidebar.then((f) => f());
      offTranslate.then((f) => f());
      offSync.then((f) => f());
      offClear.then((f) => f());
      offSettings.then((f) => f());
      offNote.then((f) => f());
      clearTimeout(noteTimer);
      offSave.then((f) => f());
    };
  });
</script>

{#snippet icon(d: string, fill = false)}
  <svg width="16" height="16" viewBox="0 0 16 16" fill={fill ? 'currentColor' : 'none'} stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path {d} /></svg>
{/snippet}

<!-- A double-click on empty toolbar or tab-strip space: the Mac does what System Settings says for a
     title-bar double-click (zoom, minimize or nothing). Only the drag region itself counts, never a
     button, tab or the address field inside it. -->
<svelte:window bind:innerWidth={winW} ondblclick={(e) => { if (e.button === 0 && (e.target as HTMLElement | null)?.getAttribute?.('data-tauri-drag-region') === '') call('title_double_click'); }} />

<nav class="tabbar" aria-label="Tabs" data-tauri-drag-region bind:this={strip} onwheel={stripWheel} ondragover={stripDragOver} ondragleave={stripDragLeave}>
  {#each snap.tabs as t, i (t.id)}
    <div
      class="tab"
      role="presentation"
      class:active={t.id === snap.active}
      class:agent={t.agent}
      class:asleep={t.asleep}
      class:pinned={t.pinned}
      style:left={t.pinned ? `${i * PIN_W}px` : undefined}
      class:dragging={t.id === dragId}
      class:overl={overId === t.id && dragId !== t.id && snap.tabs.findIndex((x) => x.id === dragId) > i}
      class:overr={overId === t.id && dragId !== t.id && snap.tabs.findIndex((x) => x.id === dragId) < i}
      title={t.pinned ? `${t.title}\n${t.url}` : t.asleep ? `Sleeping: ${t.url}` : t.url}
      draggable="true"
      ondragstart={(e) => { dragId = t.id; if (e.dataTransfer) { e.dataTransfer.effectAllowed = 'move'; e.dataTransfer.setData('application/x-iron-tab', String(t.id)); } }}
      ondragover={(e) => { if (dragId === null) return; e.preventDefault(); overId = t.id; }}
      ondrop={(e) => { e.preventDefault(); dropOn(i); }}
      ondragend={() => { dragId = overId = null; stopDragScroll(); }}
      onmousedown={(e) => { if (e.button === 1) e.preventDefault(); }}
      onauxclick={(e) => { if (e.button === 1) { e.preventDefault(); call('close_tab', { id: t.id }); } }}
      transition:slide={{ axis: 'x', duration: T(250), easing: quintOut }}
    >
      <button class="pick" onclick={() => call('switch_tab', { id: t.id })} oncontextmenu={(e) => { e.preventDefault(); call('tab_menu', { id: t.id, x: e.clientX, y: e.clientY }); }}>
        <span class="fav">{#if t.asleep}{@render icon('M12.5 9.5A5.5 5.5 0 1 1 6.5 3.5a4.5 4.5 0 0 0 6 6z')}{:else if t.fav && icons[t.fav]}<img class="ico" src={icons[t.fav]} alt="" draggable="false" />{:else}{@render icon('M8 2a6 6 0 1 0 0 12A6 6 0 0 0 8 2zM2 8h12M8 2c1.8 1.7 2.6 3.7 2.6 6S9.8 12.3 8 14C6.2 12.3 5.4 10.3 5.4 8S6.2 3.7 8 2z')}{/if}</span>
        <span class="tt">{t.title || (t.lazy ? 'Not loaded' : t.loaded ? '(no title)' : 'Loading...')}</span>
      </button>
      {#if t.audible || t.muted}<button class="spk" class:off={t.muted} title={t.muted ? 'Unmute tab' : 'Mute tab'} aria-label={t.muted ? 'Unmute tab' : 'Mute tab'} onclick={() => call('toggle_mute', { id: t.id })}>{@render icon(t.muted ? 'M2.5 6v4h2.5L8.5 13V3L5 6zM10.5 6l3 4M13.5 6l-3 4' : 'M2.5 6v4h2.5L8.5 13V3L5 6zM10.5 5.8a3 3 0 0 1 0 4.4')}</button>{/if}
      {#if !t.pinned}<button class="close" aria-label="Close tab" onclick={() => call('close_tab', { id: t.id })}>{@render icon('M4.5 4.5l7 7M11.5 4.5l-7 7')}</button>{/if}
    </div>
  {/each}
  <button class="ib plus" title="New tab" aria-label="New tab" onclick={() => call('new_tab')}>{@render icon('M8 3v10M3 8h10')}</button>
</nav>
{#if WIN}
  <!-- Windows 11 caption buttons: 46 x 38, close turns red on hover. -->
  <div class="caps">
    <button title="Minimize" aria-label="Minimize" onclick={() => call('window_button', { action: 'min', x: 0, y: 0 })}><svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><path d="M0 5h10" stroke="currentColor" /></svg></button>
    <button title="Maximize" aria-label="Maximize" onclick={() => call('window_button', { action: 'max', x: 0, y: 0 })}><svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><rect x="0.5" y="0.5" width="9" height="9" fill="none" stroke="currentColor" /></svg></button>
    <button class="x" title="Close" aria-label="Close" onclick={() => call('window_button', { action: 'close', x: 0, y: 0 })}><svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><path d="M0 0l10 10M10 0L0 10" stroke="currentColor" /></svg></button>
  </div>
{/if}

{#if searchOpen}
  <div class="tabsearch" style:top="{POP_TOP}px" style:height="{searchH}px" role="dialog" aria-label="Search tabs" in:scale={{ start: 0.97, duration: T(250), easing: quintOut }}>
    <input
      bind:this={searchInput}
      bind:value={searchText}
      oninput={() => (searchSel = 0)}
      onkeydown={searchKeys}
      onblur={() => (searchOpen = false)}
      placeholder="Search tabs"
      aria-label="Search tabs"
      spellcheck="false"
      autocomplete="off"
    />
    <ul role="listbox" aria-label="Open tabs">
      {#each searchHits as t, i (t.id)}
        <li role="option" aria-selected={i === searchSel} class:sel={i === searchSel} style:height="{ROW}px">
          <!-- mousedown, not click: the box must not lose focus (and close) first -->
          <button onmousedown={(e) => { e.preventDefault(); searchPick(t.id); }}>
            <span class="t">{t.title || t.url || 'New tab'}</span>
            <span class="u">{t.url}</span>
          </button>
        </li>
      {:else}
        <li class="none" style:height="{ROW}px">No tabs match</li>
      {/each}
    </ul>
  </div>
{/if}

<header data-tauri-drag-region>
  <div class="grp" data-tauri-drag-region>
    <div class="cap">
      <button class="ib" title="Back" aria-label="Back" onclick={() => nav('go_back')}>{@render icon('M10 3L5 8l5 5')}</button>
      <span class="div"></span>
      <button class="ib" title="Forward" aria-label="Forward" onclick={() => nav('go_forward')}>{@render icon('M6 3l5 5-5 5')}</button>
      <span class="div"></span>
      {#if loading}
        <button class="ib" title="Stop" aria-label="Stop" onclick={() => nav('stop_load')}>{@render icon('M4 4l8 8M12 4l-8 8')}</button>
      {:else}
        <button class="ib" title="Reload" aria-label="Reload" onclick={() => nav('reload')}>{@render icon('M13 8a5 5 0 1 1-1.6-3.7M13 2.5V5h-2.5')}</button>
      {/if}
    </div>
  </div>

  <div class="center" data-tauri-drag-region>
    <div class="field" class:editing={focused}>
      {#if !siteHost}<span class="mag" aria-hidden="true">{@render icon('M7 2.5a4.5 4.5 0 1 0 0 9 4.5 4.5 0 0 0 0-9zM10.5 10.5L14 14')}</span>{/if}
      <button
        class="ib in shield"
        class:gone={!siteHost}
        class:on={siteHost && siteMode !== 'off' && !NO_SHIELD[siteMode]}
        title={siteHost ? (NO_SHIELD[siteMode] ?? `Shield: ${siteMode}`) : 'Shield: -'}
        aria-label="Shield for this site"
        aria-haspopup="menu"
        bind:this={shieldBtn}
        disabled={!siteHost || siteMode === 'unavailable'}
        onclick={shieldMenu}
      >{@render icon('M8 2l5 2v4c0 3-2.2 5-5 6-2.8-1-5-3-5-6V4z')}</button>
      <form onsubmit={submit}>
        <input
          class:idle={!focused}
          aria-label="Address"
          data-rows={suggestions.length}
          placeholder="Search or enter website name"
          spellcheck="false"
          autocomplete="off"
          bind:this={input}
          bind:value={addr}
          onfocus={(e) => {
            focused = true;
            e.currentTarget.select();
          }}
          onmouseup={(e) => {
            // The click that gave focus must not drop the selection (WebKit puts the caret there).
            if (justFocused) e.preventDefault();
            justFocused = false;
          }}
          onmousedown={() => (justFocused = !focused)}
          onblur={() => {
            focused = false;
            suggestions = [];
            dropWeb();
          }}
          oninput={typed}
          onkeydown={keys}
          oncontextmenu={(e) => {
            e.preventDefault();
            call('addr_menu', { x: e.clientX, y: e.clientY });
          }}
        />
      </form>
      {#if !focused && shown}
        <span class="host">{#if insecure}<span class="ns">Not Secure</span> {/if}{shown}</span>
      {/if}
      {#if siteHost}
        <button class="ib in info" title="Site permissions" aria-label="Site permissions" aria-haspopup="dialog" aria-expanded={popKind === 'siteinfo'} bind:this={infoBtn} onclick={() => (userPop = userPop === 'siteinfo' ? null : 'siteinfo')}>{@render icon('M8 2a6 6 0 1 0 0 12A6 6 0 0 0 8 2zM8 7.2V11M8 5v.2')}</button>
      {/if}
      {#if secure || pair || pwPick || pwSave || pwNote}
        <button class="ib in key" title="Passwords" aria-label="Passwords" aria-haspopup="menu" bind:this={keyBtn} onclick={keyMenu}>{@render icon('M5 5.5a2.5 2.5 0 1 0 0 5 2.5 2.5 0 0 0 0-5zM7.5 8H14M12 8v2.5M10 8v2')}{#if pwPaired}<span class="kd" aria-hidden="true"></span>{/if}</button>
      {/if}
      {#if current && current.reader > 0}
        <button class="ib in reader" class:on={current.reader === 2} title={current.reader === 2 ? 'Leave Reader (Esc)' : 'Show Reader view'} aria-label={current.reader === 2 ? 'Leave Reader' : 'Show Reader view'} aria-pressed={current.reader === 2} onclick={() => snap.active !== null && call('toggle_reader', { id: snap.active })}>{@render icon('M3 3.5h4.5a1.5 1.5 0 0 1 1.5 1.5v8a1.5 1.5 0 0 0-1.5-1.5H3zM13 3.5H8.5A1.5 1.5 0 0 0 7 5v8a1.5 1.5 0 0 1 1.5-1.5H13z', current.reader === 2)}</button>
      {/if}
      {#if zoomPct !== 100}
        <button class="zoom" title="Reset zoom" aria-label="Zoom {zoomPct}%, click to reset" onclick={() => snap.active !== null && call('reset_zoom', { id: snap.active })}>{zoomPct}%</button>
      {/if}
      <button class="ib in star" class:marked class:keep={marked} title={marked ? 'Edit bookmark' : 'Bookmark this page'} aria-label={marked ? 'Edit bookmark' : 'Bookmark this page'} aria-haspopup="dialog" bind:this={starBtn} disabled={!current?.url} onclick={toggleBookmark}>{@render icon('M8 2l1.8 3.7 4 .6-2.9 2.8.7 4L8 11.2 4.4 13.1l.7-4L2.2 6.3l4-.6z', !!marked)}</button>

      {#if suggestions.length || webAsk}
        <ul class="pop suggest" role="listbox" aria-label="Suggestions" in:scale={{ start: 0.97, duration: T(250), easing: quintOut }} out:scale={{ start: 0.99, duration: T(150), easing: quintOut }}>
          {#if webAsk}
            <li role="presentation" class="ask" style:height="{ROW}px">
              <span class="t">Show suggestions from Google? What you type is sent to Google.</span>
              <!-- mousedown only holds the bar's focus; the choice is made on click (left button or keyboard) -->
              <button onmousedown={(e) => e.preventDefault()} onclick={() => webChoice(true)}>Turn on</button>
              <button onmousedown={(e) => e.preventDefault()} onclick={() => webChoice(false)}>No thanks</button>
            </li>
          {/if}
          {#each suggestions as s, i (s.kind + s.url)}
            <li role="option" aria-selected={i === sel} class:sel={i === sel} style:height="{ROW}px">
              <!-- mousedown, not click: the address bar must not lose focus first -->
              <button onmousedown={(e) => { e.preventDefault(); pick(s); }}>
                <span class="k" title={s.kind} aria-label={s.kind}>
                  {#if s.kind === 'tab'}{@render icon('M2 4.5h12v8H2zM2 4.5l2-2h3l1 2')}{:else if s.kind === 'bookmark'}{@render icon('M4 2h8v12l-4-3-4 3z')}{:else if s.kind === 'calc'}{@render icon('M3 8h10M8 3v10')}{:else if s.kind === 'search'}{@render icon('M7 2.5a4.5 4.5 0 1 0 0 9 4.5 4.5 0 0 0 0-9zM10.5 10.5L14 14')}{:else}{@render icon('M8 3a5 5 0 1 0 0 10A5 5 0 0 0 8 3zM8 5.5V8l2 1.5')}{/if}
                </span>
                <span class="t">{s.title || s.url}</span>
                <span class="u">{s.kind === 'calc' ? 'Copy answer' : s.url}</span>
              </button>
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </div>

  <div class="grp end" data-tauri-drag-region data-claude={task.pill}>
    {#if free}
      <!-- Agent > Let Claude Act Without Asking is on. Only the menu turns it off. -->
      <div class="pill free" role="status" title="Claude acts without asking. Purchases and sends Iron can spot still ask. Turn it off in the Agent menu."><span class="open"><span class="pd"></span><span class="pt">Acting without asking</span></span></div>
    {/if}
    {#if snap.hidden > 0}
      <!-- Pages Claude reads that Ali cannot see. Stop shuts the agent, which closes them. -->
      <div class="pill" role="status">
        <span class="open"><span class="pd"></span><span class="pt">Claude: {snap.hidden} hidden page{snap.hidden === 1 ? '' : 's'}</span></span>
        <button class="stop" title="Stop" aria-label="Stop Claude" onclick={() => call('agent_stop')}>{@render icon('M5 5h6v6H5z', true)}</button>
      </div>
    {/if}
    {#if task.pill !== 'none' && !(sidebar && pane === 'claude' && owner === task.owner)}
      <!-- Claude's task while the pane is closed. The whole pill opens the pane; Stop is its own button. -->
      <div class="pill" transition:fade={{ duration: T(200) }}>
        <button class="open" title={task.title ? `Claude: ${task.title}` : 'Claude'} onclick={showTask}>
          <span class="pd" class:off={task.pill !== 'working'}></span>
          <span class="pt">{task.pill === 'working' ? 'Claude is working' : task.pill === 'done' ? 'Claude finished' : 'Claude stopped'}</span>
          {#if task.title}<span class="pn">{task.title}</span>{/if}
        </button>
        {#if task.pill === 'working'}<button class="stop" title="Stop" aria-label="Stop Claude" onclick={stopClaude}>{@render icon('M5 5h6v6H5z', true)}</button>{/if}
      </div>
    {/if}
    <div class="cap">
      <button class="ib" title="Sidebar" aria-label="Sidebar" aria-pressed={sidebar} onclick={() => (sidebar = !sidebar)}>{@render icon('M4 3h8a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zM6 3v10')}</button>
      <button class="ib" title="Ask Claude" aria-label="Ask Claude" aria-pressed={sidebar && (pane === 'claude' || pane === 'claudeweb')} onclick={() => openPane(WIN ? 'claudeweb' : 'claude')}>{@render icon('M8 2l1.4 4.6L14 8l-4.6 1.4L8 14l-1.4-4.6L2 8l4.6-1.4z')}</button>
      <button class="ib dl" title="Downloads" aria-label={dlProg.length ? `Downloads, ${dlProg.length} running` : 'Downloads'} aria-haspopup="dialog" aria-expanded={popKind === 'downloads'} bind:this={dlBtn} onclick={() => (userPop = userPop === 'downloads' ? null : 'downloads')}
        >{@render icon('M8 2v8M5 7l3 3 3-3M3 13h10')}{#if dlProg.length}<svg class="ring" class:spin={dlFrac === null} width="26" height="26" viewBox="0 0 26 26" aria-hidden="true"
            ><circle cx="13" cy="13" r="11" pathLength="100" stroke-dasharray={`${dlFrac === null ? 25 : Math.max(2, dlFrac * 100)} 100`} /></svg
          >{/if}</button
      >
      {#if WIN}
        <!-- Windows: Iron's menus (File, Edit, View...) from one button, as Brave's app menu. -->
        <button class="ib" title="Menu" aria-label="Menu" onclick={(e) => { const r = (e.currentTarget as HTMLElement).getBoundingClientRect(); call('window_button', { action: 'menu', x: r.right - 200, y: r.bottom + 4 }); }}>{@render icon('M8 3.5v.01M8 8v.01M8 12.5v.01')}</button>
      {/if}
    </div>
  </div>
</header>
{#if loading}<div class="prog" transition:fade={{ duration: T(150) }}></div>{/if}

{#if bmOn}
  <div class="bmbar" style:top="{TABSTRIP + TOOLBAR}px" aria-label="Bookmarks bar">
    <div class="bmrow" bind:this={bmRow}>
      {#if bmFDel}
        <!-- svelte-ignore a11y_autofocus -->
        <span class="bmask" role="alertdialog" aria-label="Delete folder"><span class="bt">{folderAsk(bmFDel)}</span><button class="bmcancel" autofocus onclick={() => (bmFDel = null)} onkeydown={(e) => { if (e.key === 'Escape') bmFDel = null; }}>Cancel</button><button class="bmdelete" onclick={() => bmFDel && bmFDelete(bmFDel, true)}>Delete</button></span>
      {:else}
      {#each barFolders as f (f.id)}
        {#if bmFEdit === f.id}
          <!-- svelte-ignore a11y_autofocus -->
          <input class="bmedit bmfedit" aria-label="Folder name" value={f.name} maxlength="100" autofocus onblur={() => (bmFEdit = null)} onkeydown={(e) => { if (e.key === 'Enter') bmFRename(f, e.currentTarget.value); else if (e.key === 'Escape') bmFEdit = null; }} />
        {:else}
          <button class="bm bmf" title={f.name} aria-haspopup="menu" onclick={(e) => bmFolder(e, f, false)} oncontextmenu={(e) => { e.preventDefault(); bmFolder(e, f, true); }}>
            <span class="fav">{@render icon('M2 4.5h12v8H2zM2 4.5l2-2h3l1 2')}</span>
            <span class="bt">{f.name}</span>
          </button>
        {/if}
      {/each}
      {#each barMarks as b (b.id)}
        {#if bmEdit === b.id}
          <!-- svelte-ignore a11y_autofocus -->
          <input class="bmedit" aria-label="Bookmark name" value={b.title} maxlength="300" autofocus onblur={() => (bmEdit = null)} onkeydown={(e) => { if (e.key === 'Enter') bmRename(b.id, b.url, e.currentTarget.value); else if (e.key === 'Escape') bmEdit = null; }} />
        {:else}
          <button class="bm" title={b.url} onclick={(e) => bmClick(e, b.id, b.url)} onmousedown={(e) => { if (e.button === 1) e.preventDefault(); }} onauxclick={(e) => { if (e.button === 1) { e.preventDefault(); call('open_bookmark_tab', { id: b.id, url: b.url }); } }} oncontextmenu={(e) => { e.preventDefault(); call('bookmark_menu', { id: b.id, url: b.url, x: e.clientX, y: e.clientY }); }}>
            <span class="fav">{#if icons[hostOf(b.url)]}<img class="ico" src={icons[hostOf(b.url)]} alt="" draggable="false" />{:else}{@render icon('M4 2h8v12l-4-3-4 3z')}{/if}</span>
            <span class="bt">{b.title || hostOf(b.url)}</span>
          </button>
        {/if}
      {:else}
        {#if !barFolders.length}<span class="bmempty">Bookmarks show here. Press the star in the address field.</span>{/if}
      {/each}
      {/if}
    </div>
    {#if bmMore}<button class="bmmore" title="More bookmarks" aria-label="More bookmarks" onclick={() => openPane('bookmarks')}>&raquo;</button>{/if}
  </div>
{/if}

<div class="slim" style:top="{topInset - slim * SLIM}px">
  <!-- First, so the bars below never move it while Ali aims at Allow. -->
  {#if confirm}<AgentBar {confirm} bind:rows={agentRows} />{/if}
  {#if storageError}<p class="bar danger" role="alert">{storageError}</p>{/if}
  {#if offer > 0}
    <div class="bar" role="status">
      <span>Restore {offer} tab{offer === 1 ? '' : 's'} from last time?</span>
      <button onclick={() => resolveOffer('restore_session')}>Restore</button>
      <button onclick={() => resolveOffer('dismiss_session')}>Not now</button>
    </div>
  {/if}
  {#if stuck}
    <div class="bar" role="status">
      <span>Video stuck?</span>
      <button onclick={() => call('watchdog_reload', { tab: snap.active })}>Reload without blocking</button>
      <button onclick={() => call('watchdog_dismiss', { tab: snap.active })}>Not now</button>
    </div>
  {/if}
  {#if findOpen}{#key findSeq}<FindBar onclose={closeFind} result={findResult} initial={findInitial} />{/key}{/if}
  {#if note}<p class="bar" role="status">{note}</p>{/if}
  {#if error}<p class="bar danger" role="alert">{error}</p>{/if}
</div>

{#if sidebar}
  <aside in:fly={{ x: -sideW, duration: T(220), easing: quintOut }} out:fly={{ x: -sideW, duration: T(180), easing: quintOut }} style:top="{topInset}px" style:width="{sideW}px">
    {#if solo}
      <div class="head"><span>{pane === 'sync' ? 'Sync needs a check' : pane === 'clear' ? 'Clear Browsing Data' : pane === 'settings' ? 'Settings' : pane === 'passwords' ? 'Passwords' : pane === 'claudeweb' ? 'Claude' : 'Ask Claude'}</span><button class="ib" title="Close" aria-label="Close" onclick={() => (sidebar = false)}>{@render icon('M4.5 4.5l7 7M11.5 4.5l-7 7')}</button></div>
    {:else}
    <div class="seg" role="tablist" aria-label="Sidebar">
      <button role="tab" aria-selected={pane === 'bookmarks'} class:on={pane === 'bookmarks'} onclick={() => (pane = 'bookmarks')}>Bookmarks</button>
      <button role="tab" aria-selected={pane === 'history'} class:on={pane === 'history'} onclick={() => (pane = 'history')}>History</button>
    </div>
    {/if}
    {#if pane === 'history'}
      <HistoryView onopen={(u) => open(u, 'link')} />
    {:else if pane === 'bookmarks'}
      <BookmarksView onopen={(u) => open(u, 'bookmark')} onchange={loadBookmarks} />
    {:else if pane === 'clear'}
      <ClearDataView />
    {:else if pane === 'settings'}
      <SettingsView />
    {:else if pane === 'passwords'}
      <PasswordsView />
    {:else if pane === 'sync'}
      <SyncCheckView ondone={() => { sidebar = false; loadBookmarks(); }} />
    {:else if pane === 'claudeweb'}
      <div class="cw" bind:this={cwBox}></div>
    {:else if pane === 'claude' && owner !== null && chats[owner]}
      <ClaudePanel tab={current ? snap.active : null} {free} {owner} url={current?.url ?? ''} doc={current?.doc ?? 0} title={current?.title || shown} onswitch={showTask} />
    {/if}
  </aside>
{/if}

<!-- Claude's tabs: Rust sits the page 3 px inside the content area, so this frame shows around it. -->
{#if current?.agent}<div class="agentframe" style:left="{leftInset}px" style:top="{topInset}px" aria-hidden="true"></div>{/if}

{#if current?.home}
  <Home left={leftInset} top={topInset} {bookmarks} onopen={open} />
{/if}

{#if current?.failed}
  <main class="errpage" style:left="{leftInset}px" style:top="{topInset}px">
    {#if current.crashed}
      <h1>This page stopped</h1>
      <p class="addr">{current.url || current.target}</p>
      <button class="plain" onclick={() => nav('reload')}>Reload</button>
    {:else}
      <h1>Can't open this page</h1>
      <p class="addr">{current.target}</p>
      <p>The page did not load. Check the address and your connection.</p>
      <button class="plain" onclick={() => nav('reload')}>Retry</button>
    {/if}
  </main>
{/if}

<style>
  .tabbar { position: absolute; left: 0; top: 0; right: 0; height: 38px; display: flex; align-items: center; gap: 2px; padding: 0 8px 0 78px; background: var(--win); overflow-x: auto; overflow-y: hidden; scrollbar-width: none; }
  .tabbar::-webkit-scrollbar { display: none; }
  :global(html.win) .tabbar { padding: 0 146px 0 8px; }
  .caps { position: absolute; top: 0; right: 0; height: 38px; display: flex; z-index: 5; background: var(--win); }
  .caps button { width: 46px; height: 38px; display: grid; place-items: center; color: var(--text); transition: background-color 0.1s ease-out; }
  .caps button:hover { background: var(--hover); }
  .caps button.x:hover { background: #c42b1c; color: #fff; }
  header { position: absolute; left: 0; top: 38px; right: 0; height: 44px; display: grid; grid-template-columns: auto 1fr auto; align-items: center; gap: 12px; padding: 0 8px; background: var(--win); border-bottom: 1px solid var(--hairline); }
  .grp { display: flex; align-items: center; gap: 6px; flex: none; }
  .center { display: flex; justify-content: center; min-width: 0; }
  .cap { display: flex; align-items: center; height: 32px; border-radius: 16px; border: 1px solid var(--capsule-line); background: var(--field); box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.08); }
  .pill { display: flex; align-items: center; height: 32px; min-width: 0; max-width: 240px; border-radius: 16px; border: 1px solid var(--capsule-line); background: var(--field); box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.08); }
  .pill .open { display: flex; align-items: center; gap: 6px; min-width: 0; height: 100%; padding: 0 12px; border-radius: 16px; font-size: 12px; }
  .pill .pt { flex: none; white-space: nowrap; }
  .pill .pn { min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; color: var(--text-2); }
  .pill .stop { flex: none; width: 28px; height: 28px; margin-right: 1px; display: grid; place-items: center; border-radius: 14px; color: var(--accent); }
  .pd { flex: none; width: 6px; height: 6px; border-radius: 3px; background: var(--accent); animation: pd 1s ease-in-out infinite; }
  .pd.off { animation: none; background: var(--text-2); }
  @keyframes pd { 50% { opacity: 0.25; } }
  .div { width: 1px; height: 14px; background: var(--hairline); }
  .ib { width: 32px; height: 100%; display: grid; place-items: center; flex: none; border-radius: 16px; transition: background-color 0.15s ease-out, opacity 0.15s ease-out; }
  .ib:active:not(:disabled) { background: var(--hairline); }
  .ib[aria-pressed='true'] { background: var(--hover); }
  .plus { width: 28px; height: 28px; border-radius: 14px; position: sticky; right: 8px; background: var(--win); z-index: 2; }
  .dl { position: relative; }
  .ring { position: absolute; inset: 0; margin: auto; transform: rotate(-90deg); pointer-events: none; }
  .ring circle { fill: none; stroke: var(--accent); stroke-width: 2; stroke-linecap: round; transition: stroke-dasharray 0.25s linear; }
  .ring.spin { animation: dlspin 1s linear infinite; }
  @keyframes dlspin { to { transform: rotate(270deg); } }

  /* Fills the room between the side groups, like Brave; capped so it stays a pill, not a bar. */
  .field { position: relative; display: flex; align-items: center; width: 100%; max-width: 720px; height: 32px; border-radius: 16px; border: 1px solid var(--capsule-line); background: var(--field); box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.08), 0 0 0 0 transparent; transition: background-color 0.15s ease-out, box-shadow 0.15s ease-out; }
  .field.editing, .field:focus-within { background: var(--field-focus); box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.08), 0 0 0 2px var(--accent); }
  .in { width: 26px; height: 26px; margin: 0 2px; border-radius: 13px; }
  .mag { position: absolute; left: 10px; display: grid; color: var(--text-2); pointer-events: none; }
  .shield.gone { visibility: hidden; }
  .shield { color: var(--text-2); }
  .shield.on { color: var(--accent); }
  .field form { flex: 1; min-width: 0; height: 100%; }
  input { width: 100%; height: 100%; padding: 0 4px; border: 0; background: none; outline: none; }
  input.idle { color: transparent; caret-color: transparent; text-align: center; }
  input.idle::placeholder { color: var(--text-2); }
  input.idle::selection { background: none; }
  .host { position: absolute; left: 36px; right: 36px; text-align: center; pointer-events: none; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .ns { color: var(--text-2); }
  .key { position: relative; color: var(--text-2); }
  .kd { position: absolute; top: 4px; right: 4px; width: 5px; height: 5px; border-radius: 3px; background: var(--accent); }
  .zoom { flex: none; height: 22px; margin: 0 2px; padding: 0 8px; border: 1px solid var(--hairline); border-radius: 11px; font-size: 12px; color: var(--text-2); }
  .zoom:hover { background: var(--hover); }
  .star { opacity: 0; }
  .field:hover .star, .field:focus-within .star, .star.keep { opacity: 1; }
  .star.marked { color: var(--accent); }
  .reader.on { color: var(--accent); }
  /* The load line sits on the toolbar's lower edge; only transform and opacity change, so it costs no layout. */
  .prog { position: absolute; left: 0; right: 0; top: 80px; height: 2px; z-index: 3; pointer-events: none; background: var(--accent); transform-origin: left; animation: load 1.2s ease-out infinite; }
  @keyframes load { 0% { transform: scaleX(0.05); } 70% { transform: scaleX(0.9); } 100% { transform: scaleX(1); opacity: 0.3; } }

  .tabsearch { position: fixed; left: 50%; transform: translateX(-50%); width: min(520px, calc(100% - 32px)); box-sizing: border-box; padding: 4px; background: var(--popover); border-radius: 12px; box-shadow: var(--shadow); z-index: 6; }
  .tabsearch input { width: 100%; height: 36px; box-sizing: border-box; margin-bottom: 4px; padding: 0 10px; border: 1px solid var(--hairline); border-radius: 8px; background: none; color: inherit; font: inherit; outline: none; }
  .tabsearch ul { margin: 0; padding: 0; list-style: none; }
  .tabsearch li { display: flex; align-items: center; }
  .tabsearch li button { flex: 1; min-width: 0; height: 100%; display: flex; align-items: center; gap: 8px; padding: 0 8px; text-align: left; }
  .tabsearch li.sel { background: color-mix(in srgb, var(--accent) 15%, transparent); border-radius: 6px; }
  .tabsearch li.none { padding: 0 8px; color: var(--text-2); }
  .tabsearch .t { flex: 0 1 auto; max-width: 50%; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .tabsearch .u { flex: 1; min-width: 0; font-size: 12px; color: var(--text-2); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .pop { position: absolute; left: 0; right: 0; top: calc(100% + 3px); margin: 0; padding: 4px; list-style: none; background: var(--popover); border-radius: 12px; box-shadow: var(--shadow); z-index: 5; transform-origin: top center; }
  .pop li { display: flex; }
  .pop li button { flex: 1; min-width: 0; height: 100%; display: flex; align-items: center; gap: 8px; padding: 0 8px; text-align: left; }
  .pop li.sel { background: color-mix(in srgb, var(--accent) 15%, transparent); border-radius: 6px; }
  .pop .k { flex: none; display: grid; color: var(--text-2); }
  .pop .t { flex: 0 1 auto; max-width: 50%; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .pop li.ask { align-items: center; gap: 8px; padding: 0 8px; }
  .pop li.ask .t { flex: 1; max-width: none; }
  .pop li.ask button { flex: none; height: 26px; padding: 0 10px; border-radius: 6px; background: color-mix(in srgb, var(--accent) 15%, transparent); }
  .pop .u { flex: 1; min-width: 0; font-size: 12px; color: var(--text-2); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }

  .tab { position: relative; flex: 0 1 220px; min-width: 90px; height: 30px; display: flex; align-items: center; border-radius: 8px; transition: background-color 0.25s cubic-bezier(0.22, 1, 0.36, 1), box-shadow 0.25s cubic-bezier(0.22, 1, 0.36, 1); }
  .tab:hover:not(.active) { background: var(--hover); }
  .tab + .tab::before { content: ''; position: absolute; left: -1px; top: 8px; bottom: 8px; width: 1px; background: var(--hairline); transition: opacity 0.15s ease-out; }
  .tab.active::before, .tab:hover::before, .tab.active + .tab::before, .tab:hover + .tab::before { opacity: 0; }
  .tab.active { background: var(--tab-active); box-shadow: 0 1px 2px rgba(0, 0, 0, 0.15); }
  .pick { flex: 1; min-width: 0; height: 100%; display: flex; align-items: center; gap: 6px; padding: 0 4px 0 8px; text-align: left; }
  .tab:hover .pick, .tab.active .pick { background: none; }
  .fav { flex: none; width: 16px; height: 16px; color: var(--text-2); opacity: 0.7; }
  .fav:has(.ico) { opacity: 1; }
  .ico { display: block; width: 16px; height: 16px; object-fit: contain; }
  .tab.pinned { flex: 0 0 34px; min-width: 34px; position: sticky; z-index: 2; }
  .tab.pinned:not(.active):not(:hover) { background: var(--win); }
  .tab.pinned .tt { display: none; }
  .tab.dragging { opacity: 0.5; }
  .tab.overl { box-shadow: inset 2px 0 0 var(--accent); }
  .tab.overr { box-shadow: inset -2px 0 0 var(--accent); }
  .tt { min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .tab.active .tt { font-weight: 500; }
  .tab.asleep .tt { opacity: 0.6; }
  .spk { flex: none; width: 20px; height: 20px; display: grid; place-items: center; color: var(--text-2); }
  .spk.off { opacity: 0.7; }
  .tab.pinned .spk { display: none; }
  .close { flex: none; width: 20px; height: 20px; margin-right: 4px; display: grid; place-items: center; opacity: 0; color: var(--text-2); transition: opacity 0.15s ease-out, background-color 0.15s ease-out; }
  .tab:hover .close, .tab.active .close, .close:focus-visible { opacity: 1; }

  .tab.agent::after { content: ''; position: absolute; left: 10px; right: 10px; bottom: 0; height: 3px; border-radius: 2px; background: var(--accent); }
  .agentframe { position: absolute; right: 0; bottom: 0; border: 3px solid var(--accent); pointer-events: none; }

  .bmbar { position: absolute; left: 0; right: 0; height: 28px; display: flex; align-items: center; gap: 4px; padding: 0 8px; background: var(--win); border-bottom: 1px solid var(--hairline); font-size: 12px; box-sizing: border-box; }
  .bmrow { flex: 1; min-width: 0; display: flex; align-items: center; gap: 2px; overflow: hidden; }
  .bm { flex: none; max-width: 160px; height: 22px; padding: 0 6px; display: flex; align-items: center; gap: 5px; border-radius: 4px; }
  .bt { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .bmedit { height: 22px; width: 160px; margin: 0; font-size: 12px; }
  .bmask { display: flex; align-items: center; gap: 6px; min-width: 0; }
  .bmask button { flex: none; height: 22px; padding: 0 8px; border-radius: 4px; }
  .bmdelete { color: var(--danger, #c0392b); }
  .bmmore { flex: none; height: 22px; padding: 0 6px; color: var(--text-2); }
  .bmempty { color: var(--text-2); white-space: nowrap; }
  .slim { position: absolute; left: 0; right: 0; }
  .bar { height: 28px; margin: 0; padding: 0 12px; display: flex; align-items: center; gap: 8px; font-size: 12px; background: var(--win); border-bottom: 1px solid var(--hairline); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .bar button { height: 20px; padding: 0 8px; color: var(--accent); }
  .bar.danger { color: var(--danger); }

  aside { position: absolute; left: 0; bottom: 0; padding: 8px; background: var(--win); border-right: 1px solid var(--hairline); display: flex; flex-direction: column; gap: 6px; }
  .head { display: flex; align-items: center; justify-content: space-between; flex: none; height: 28px; padding: 0 0 0 8px; font-weight: 500; }
  .head .ib { width: 28px; height: 28px; }
  .cw { flex: 1; min-height: 0; margin: 0 -8px -8px; }
  .seg { display: flex; padding: 2px; border-radius: 8px; background: var(--field); flex: none; }
  .seg button { flex: 1; height: 24px; font-size: 12px; border-radius: 6px; }
  .seg button.on { background: var(--tab-active); box-shadow: 0 1px 2px rgba(0, 0, 0, 0.15); }

  .errpage { position: absolute; right: 0; bottom: 0; background: var(--page); display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 8px; text-align: center; padding: 24px; }
  .errpage h1 { font-size: 15px; font-weight: 600; margin: 0; }
  .errpage p { margin: 0; color: var(--text-2); }
  .errpage .addr { max-width: 80%; overflow-wrap: anywhere; font-size: 12px; }
  .plain { height: 28px; padding: 0 16px; background: var(--field); }
</style>
