// The Claude sidebar task, kept outside the pane so it survives the pane closing: the chrome's
// task pill and the pane both read it. Nothing runs while idle. A timer exists only (a) for the few
// seconds the pill lingers after an end and (b) while Rust runs a job this window did not start
// (the chrome was reloaded), polled with `claude_status` until it ends.
// Answers are plain text only, never HTML (page text is untrusted).
import { invoke, Channel } from '@tauri-apps/api/core';

type Ev = { kind: 'text'; text: string } | { kind: 'done' } | { kind: 'error'; text: string };
type Status = { busy: boolean; acting: boolean; job: number; tab: number | null; title: string; url: string; doc: number };

export const LINGER_MS = 3500;
const HISTORY_MAX = 20;

export const task = $state({
  busy: false,
  // The mode of the latest run.
  acting: false,
  // Where the latest run started, so the pane can tell when the page it answered about is gone.
  tab: null as number | null,
  url: '',
  doc: 0,
  title: '',
  // Rust's id for the running job (0 until known). Stop names it, so it never stops another job.
  job: 0,
  // The question of the latest run ('' when the run was adopted from Rust), its answer and note.
  question: '',
  answer: '',
  note: '',
  // Earlier questions and answers of this chat, oldest first, shown above the latest. Memory only,
  // capped. Each new message sends them to Claude (claude.rs `earlier` caps and escapes them), so
  // what Claude remembers is what the pane shows. New chat empties it.
  history: [] as { q: string; a: string; note: string }[],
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

export async function ask(q: { tab: number; url: string; doc: number; title: string; question: string; act: boolean }) {
  if (task.busy) return;
  const mine = ++run;
  clearTimeout(linger);
  own = true;
  // Stop pressed before the job has started waits for its id here.
  let known: (id: number) => void = () => {};
  jobKnown = new Promise<number>((r) => (known = r));
  keep();
  const history = task.history.filter((t) => t.q || t.a).map((t) => ({ q: t.q, a: t.a }));
  Object.assign(task, { acting: q.act, tab: q.tab, url: q.url, doc: q.doc, title: q.title, job: 0, question: q.question.trim(), answer: '', note: '', busy: true, pill: 'working' });
  const ch = new Channel<Ev>();
  ch.onmessage = (e) => {
    if (mine !== run) return;
    if (e.kind === 'text') task.answer += e.text;
    else {
      if (e.kind === 'error') task.note = e.text;
      finish(e.kind === 'error' ? 'stopped' : 'done');
    }
  };
  try {
    // Rust answers with the id of the job it reserved for this question.
    const id = await invoke<number>('claude_ask', { tab: q.tab, question: q.question, act: q.act, history, onEvent: ch });
    if (mine === run) task.job = id;
    known(id);
  } catch (e) {
    known(0);
    if (mine === run) {
      task.note = String(e);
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
function keep() {
  if (task.question || task.answer || task.note) task.history = [...task.history, { q: task.question, a: task.answer, note: task.note }].slice(-HISTORY_MAX);
  Object.assign(task, { question: '', answer: '', note: '' });
}

// The chrome sees another tab or page (also while the pane is closed). A running question stops (its
// page is gone) and the latest answer moves up into the earlier turns, so it is never shown as the
// answer about the new page. The chat itself stays, as in Claude in Chrome. An agent run belongs to
// the task, not the page.
export function leave(tab: number | null, url: string, doc: number) {
  seen = { tab, doc };
  if (task.acting || (task.tab === tab && task.url === url && task.doc === doc)) return;
  if (own && task.busy) cancelJob(jobKnown);
  applied = ++seq; // a status request already in flight is now older than this change: drop its reply
  run++;
  own = false;
  keep();
  Object.assign(task, { busy: false, pill: 'none' });
}

// New chat: Claude's next message starts with no earlier turns. Not while a run is going.
export function newChat() {
  if (task.busy) return;
  run++;
  Object.assign(task, { question: '', answer: '', note: '', history: [], pill: 'none' });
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
      Object.assign(task, { busy: true, acting: st.acting, tab: st.tab, url: st.url, doc: st.doc, title: st.title, job: st.job, question: '', answer: '', note: 'Claude is still working on your last request.', pill: 'working' });
    }
    if (here) poll = setTimeout(sync, 500);
  } else if (task.busy) {
    task.note = 'Claude finished your last request.';
    finish('done');
  }
}
