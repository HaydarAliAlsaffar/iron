// The Claude sidebar's state, kept outside the pane so it survives the pane closing.
// Each tab has its own sidebar and chat (01/12/26, like Claude in Chrome): `chats` holds them by
// owner tab. Tabs Claude opens for a job show the chat of the tab it was asked from (Rust's `side`).
// Only one Claude run goes at a time (claude.rs), so the run itself (`task`) is one: the chrome's
// task pill and the pane both read it, and `task.owner` says whose chat it writes to.
// Nothing runs while idle. A timer exists only (a) for the few seconds the pill lingers after an
// end and (b) while Rust runs a job this window did not start (the chrome was reloaded), polled with
// `claude_status` until it ends.
// Answers are plain text only, never HTML (page text is untrusted).
import { invoke, Channel } from '@tauri-apps/api/core';

type Ev = { kind: 'text'; text: string } | { kind: 'done' } | { kind: 'error'; text: string };
type Status = { busy: boolean; acting: boolean; job: number; tab: number | null; owner: number | null; title: string; url: string; doc: number };
// `tr`: a Translate Page turn, never carried into another tab's chat.
type Turn = { q: string; a: string; note: string; tr?: boolean };

export const LINGER_MS = 3500;
const HISTORY_MAX = 20;

// One tab's chat. `question`, `answer` and `note` are the latest run; earlier ones are in `history`
// (memory only, capped), shown above it. Each new message sends them to Claude (claude.rs `earlier`
// caps and escapes them), so what Claude remembers is what the pane shows. New chat empties it.
// `draft` is the unsent text in the box, `act` the Let Claude act switch, `project` the DevVault
// project picked for agent mode ('' for none; a name only, Rust finds and checks the folder). `url`,
// `doc` and `acting` are the page and mode of the latest run, so its answer is moved up when that
// page is gone. `from` is the title of the tab whose chat this one continues ('' for none, `carry`),
// and `fresh` is set by New chat, so an empty chat after it starts clean.
export type Chat = { question: string; answer: string; note: string; tr?: boolean; history: Turn[]; draft: string; act: boolean; project: string; url: string; doc: number; acting: boolean; from: string; fresh: boolean };

// The chats by owner tab id. A closed tab's chat goes (`dropChat`).
export const chats: Record<number, Chat> = $state({});

// The chat of owner tab `tab`, made empty if it has none. Call it from events and effects, never
// while drawing.
export function chat(tab: number): Chat {
  if (!chats[tab]) chats[tab] = { question: '', answer: '', note: '', history: [], draft: '', act: false, project: '', url: '', doc: 0, acting: false, from: '', fresh: false };
  return chats[tab];
}

export function dropChat(tab: number) {
  delete chats[tab];
}

// The chat Ali sent a message in last, in this window (each window has its own chrome, so its own
// copy of this file), and the title of its tab then. It outlives its tab, so a closed tab's chat can
// still be continued. Memory only.
export const lastUsed: { owner: number | null; title: string; chat: Chat | null } = $state({ owner: null, title: '', chat: null });

// Every turn a chat shows, the latest included.
function turnsOf(c: Chat): Turn[] {
  return [...c.history, { q: c.question, a: c.answer, note: c.note, tr: c.tr }].filter((t) => (t.q || t.a) && !t.tr).map((t) => ({ ...t }));
}

// What an empty chat in owner tab `owner` would continue (10/12/26, Ali: the sidebar "has no
// memory"): the turns of the chat used last in this window, if that is another tab's and has some.
// Not after New chat. The turns go through the usual history, so Rust caps and escapes them.
export function carry(owner: number): { title: string; turns: Turn[] } | null {
  const c = chats[owner];
  const src = lastUsed.chat;
  if (!c || c.fresh || c.history.length || c.question || c.answer || c.note || !src || lastUsed.owner === owner) return null;
  const turns = turnsOf(src).slice(-HISTORY_MAX);
  return turns.length ? { title: lastUsed.title || 'another tab', turns } : null;
}

export const task = $state({
  busy: false,
  // The mode of the latest run.
  acting: false,
  // The tab the latest run was asked from (Rust's), and the tab whose chat shows it.
  tab: null as number | null,
  owner: null as number | null,
  // The page the latest run started on, so a question stops when that page is gone.
  url: '',
  doc: 0,
  title: '',
  // Rust's id for the running job (0 until known). Stop names it, so it never stops another job.
  job: 0,
  // What the pill shows. 'done' and 'stopped' last LINGER_MS, then it is 'none'.
  pill: 'none' as 'none' | 'working' | 'done' | 'stopped',
});

let run = 0; // events from an older run are ignored
let seq = 0; // status requests sent
let applied = 0; // the newest status request whose answer was used
let own = false; // this window holds the run's Channel
let linger: ReturnType<typeof setTimeout> | undefined;
let poll: ReturnType<typeof setTimeout> | undefined;

function finish(how: 'done' | 'stopped') {
  task.busy = false;
  own = false;
  task.pill = how;
  clearTimeout(linger);
  linger = setTimeout(() => (task.pill = 'none'), LINGER_MS);
}

// `carry: false` (Translate Page) never continues another tab's chat.
export async function ask(q: { tab: number; owner: number; url: string; doc: number; title: string; question: string; act: boolean; project?: string; carry?: boolean }) {
  if (task.busy) return;
  const mine = ++run;
  clearTimeout(linger);
  own = true;
  // Stop pressed before the job has started waits for its id here.
  let known: (id: number) => void = () => {};
  jobKnown = new Promise<number>((r) => (known = r));
  // The run writes to the chat it was asked in, wherever Ali is when its words come.
  const c = chat(q.owner);
  const from = q.carry === false ? null : carry(q.owner);
  keep(c);
  if (from) Object.assign(c, { history: from.turns, from: from.title });
  // Translate Page never becomes the chat to continue.
  if (q.carry !== false) Object.assign(lastUsed, { owner: q.owner, title: q.title, chat: c });
  const history = c.history.filter((t) => t.q || t.a).map((t) => ({ q: t.q, a: t.a }));
  Object.assign(c, { question: q.question.trim(), answer: '', note: '', tr: q.carry === false, url: q.url, doc: q.doc, acting: q.act });
  Object.assign(task, { acting: q.act, tab: q.tab, owner: q.owner, url: q.url, doc: q.doc, title: q.title, job: 0, busy: true, pill: 'working' });
  const ch = new Channel<Ev>();
  ch.onmessage = (e) => {
    if (mine !== run) return;
    if (e.kind === 'text') c.answer += e.text;
    else {
      if (e.kind === 'error') c.note = e.text;
      finish(e.kind === 'error' ? 'stopped' : 'done');
    }
  };
  try {
    // Rust answers with the id of the job it reserved for this question.
    const project = q.act && q.project ? q.project : undefined;
    const id = await invoke<number>('claude_ask', { tab: q.tab, question: q.question, act: q.act, history, project, onEvent: ch });
    if (mine === run) task.job = id;
    known(id);
  } catch (e) {
    known(0);
    if (mine === run) {
      c.note = String(e);
      task.busy = false;
      own = false;
      task.pill = 'none';
    }
  }
}

// The id of the job this window is showing. Stop and `leave` name it, so a Stop reaches only that
// job (Rust ignores an id that has ended). With no id they fall back to stopping whatever runs, and
// only while this window shows a running job, so Stop is never a silent no-op.
let jobKnown: Promise<number> = Promise.resolve(0);

function cancelJob(known: Promise<number>) {
  known.then((id) => invoke('claude_cancel', id ? { job: id } : {})).catch(() => {});
}

export function stop() {
  if (task.busy) cancelJob(jobKnown);
}

// The page the chrome shows now (set by `leave`), so a status reply about another page is not adopted.
let seen: { tab: number | null; doc: number } | null = null;

// The latest question and answer move up into the earlier turns.
function keep(c: Chat) {
  if (c.question || c.answer || c.note) c.history = [...c.history, { q: c.question, a: c.answer, note: c.note, tr: c.tr }].slice(-HISTORY_MAX);
  Object.assign(c, { question: '', answer: '', note: '', tr: false });
}

// The chrome sees another tab or page (also while the pane is closed). A running question stops: an
// answer belongs to the page you are looking at (Rust stops it too). An agent run belongs to the
// task, not the page, and goes on. A tab's own latest answer about a page it has left moves up into
// its earlier turns, so it is never shown as the answer about the new page. Other tabs' chats stay.
export function leave(tab: number | null, url: string, doc: number) {
  seen = { tab, doc };
  if (!task.acting && !(task.tab === tab && task.url === url && task.doc === doc)) {
    if (own && task.busy) cancelJob(jobKnown);
    if (task.busy) {
      applied = ++seq; // a status request already in flight is now older than this change: drop its reply
      run++;
      own = false;
      const c = task.owner === null ? undefined : chats[task.owner];
      if (c) c.note = 'Stopped when you left the page.';
    }
    Object.assign(task, { busy: false, pill: 'none' });
  }
  const c = tab === null ? undefined : chats[tab];
  if (c && !c.acting && (c.url !== url || c.doc !== doc)) {
    keep(c);
    Object.assign(c, { url, doc });
  }
}

// New chat in owner tab `owner`: its next message starts with no earlier turns, and does not continue
// another tab's chat either. Not while its run goes.
export function newChat(owner: number) {
  if (task.busy && task.owner === owner) return;
  const c = chats[owner];
  if (c) Object.assign(c, { question: '', answer: '', note: '', history: [], from: '', fresh: true });
  if (task.owner === owner) task.pill = 'none';
}

// Is a job running that this window did not start? Asks Rust once and, while one runs, every 500 ms.
// Answers can arrive out of order, so each request is numbered and one older than an answer already
// used is dropped (a late "busy" must not bring a finished job back).
export async function sync() {
  if (own) return;
  const mine = ++seq;
  let st: Status;
  try {
    st = await invoke<Status>('claude_status');
  } catch {
    return;
  }
  if (own || mine < applied) return;
  applied = mine;
  clearTimeout(poll);
  if (st.busy) {
    // A question belongs to the page it was asked on: a reply about another page is not adopted.
    const here = st.acting || !seen || (seen.tab === st.tab && seen.doc === st.doc);
    // A new job id (nothing shown yet, or the job was replaced between polls): take on that job's
    // own tab, page, kind and id, so Stop always targets the job that is running.
    if (here && (!task.busy || task.job !== st.job)) {
      jobKnown = Promise.resolve(st.job);
      const owner = st.owner ?? st.tab;
      if (owner !== null) {
        const c = chat(owner);
        keep(c);
        Object.assign(c, { note: 'Claude is still working on your last request.', url: st.url, doc: st.doc, acting: st.acting });
      }
      Object.assign(task, { busy: true, acting: st.acting, tab: st.tab, owner, url: st.url, doc: st.doc, title: st.title, job: st.job, pill: 'working' });
    }
    if (here) poll = setTimeout(sync, 500);
  } else if (task.busy) {
    const c = task.owner === null ? undefined : chats[task.owner];
    if (c) c.note = 'Claude finished your last request.';
    finish('done');
  }
}
