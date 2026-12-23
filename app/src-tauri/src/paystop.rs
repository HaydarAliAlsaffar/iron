// The one stop left for Claude in Iron (Ali, 23/12/26): paying. There is no bar. A tool that would
// pay (risk.rs: a purchase reason, a payment page, a script that reads as paying) refuses, and its
// message tells Claude to stop and ask the user in the chat.
//
// The allowance: when Ali's next message in that same sidebar chat comes in, the run it starts may
// pay on the same site (host) for the whole run (round 1, 23/12/26), and the allowance ends with
// the run, New chat or Stop. Where it comes from:
// - A stop is recorded only here, by Iron's own tool refusal in a sidebar job (`pay`).
// - It turns into an allowance only in `next_run`, which claude.rs calls from the chrome's
//   `claude_ask` (ipc_guard: a web page cannot call it). So page text can make Claude hit a stop,
//   but never pass one.
// - Any next message takes the record, used or not. New chat (no earlier turns) drops it.
// - Outside clients (agent.sock, job 0) never get one: a payment just refuses.
// - A purchase over two sites (a shop, then its payment host): a stop in a run that already holds an
//   allowance carries those hosts into the new record, so after each site's own stop and yes the
//   next run may pay on all of them (round 2).
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

/// The stops and allowances. Pure, so the tests need no globals.
#[derive(Default)]
pub struct Book {
    /// Chat (its owner tab) -> the hosts its next run may pay on after the user's next message: the
    /// last stop's host, plus the hosts the stopped run already held.
    stopped: BTreeMap<u32, Vec<String>>,
    /// Sidebar job -> the hosts it may pay on until the job ends.
    allowed: BTreeMap<u64, Vec<String>>,
    /// Sidebar job -> the allowed hosts it really paid on (only these carry into a new stop).
    used: BTreeMap<u64, Vec<String>>,
}

impl Book {
    /// A tool of job `job` (0: an outside client) would pay on `host`. True: the job's allowance is
    /// for exactly this host (it stays for the rest of the run). False: refused; for a sidebar job of
    /// chat `owner` the stop is recorded for the user's next message.
    pub fn pay(&mut self, job: u64, owner: u32, host: &str) -> bool {
        if job == 0 {
            return false;
        }
        if self.allowed.get(&job).is_some_and(|a| a.iter().any(|h| h == host)) {
            let used = self.used.entry(job).or_default();
            if !used.iter().any(|h| h == host) {
                used.push(host.to_string());
            }
            return true;
        }
        // The first stop of a run is the one Claude reports and asks about: a later one (a late
        // navigation, a second try) never replaces it (round 3). The record starts each run empty
        // (`next_run` takes it).
        if owner != 0 && !self.stopped.contains_key(&owner) {
            let mut hosts: Vec<String> = self.used.get(&job).cloned().unwrap_or_default();
            if !hosts.iter().any(|h| h == host) {
                hosts.push(host.to_string());
            }
            self.stopped.insert(owner, hosts);
        }
        false
    }

    /// The user pressed Stop in chat `owner`: its recorded stop goes (Stop is never a yes).
    pub fn forget(&mut self, owner: u32) {
        self.stopped.remove(&owner);
    }

    /// The user's next message in chat `owner` starts job `job`. A stop recorded for that chat becomes
    /// that job's allowance, and the host is returned so Claude can be told. `fresh` (New chat) drops it.
    pub fn next_run(&mut self, owner: u32, job: u64, fresh: bool) -> Option<Vec<String>> {
        let hosts = self.stopped.remove(&owner)?;
        if fresh || job == 0 {
            return None;
        }
        self.allowed.insert(job, hosts.clone());
        Some(hosts)
    }

    /// Job `job` ended: its allowance, used or not, goes.
    pub fn ended(&mut self, job: u64) {
        self.allowed.remove(&job);
        self.used.remove(&job);
    }

    /// Stop (the kill switch): every stop and allowance goes.
    pub fn clear(&mut self) {
        self.stopped.clear();
        self.allowed.clear();
        self.used.clear();
    }
}

static BOOK: Mutex<Book> = Mutex::new(Book { stopped: BTreeMap::new(), allowed: BTreeMap::new(), used: BTreeMap::new() });

fn book() -> MutexGuard<'static, Book> {
    BOOK.lock().unwrap_or_else(|e| e.into_inner())
}

/// May the call with stop mark `seen` pay on `host` now?
pub fn may_pay(seen: u64, host: &str) -> bool {
    let job = crate::agent::job_of(seen);
    let owner = crate::claude::job_owner(job);
    let mut b = book();
    // Checked under the lock: a Stop or the run's end clears the book under it after the marks change.
    if crate::agent::stopped(seen) {
        return false;
    }
    b.pay(job, owner, host)
}

pub fn forget(owner: u32) {
    book().forget(owner);
}

pub fn next_run(owner: u32, job: u64, fresh: bool) -> Option<Vec<String>> {
    book().next_run(owner, job, fresh)
}

/// The hosts job `job`'s allowance covers (tabs.rs takes them when a watch is armed).
pub fn allowed(job: u64) -> Vec<String> {
    book().allowed.get(&job).cloned().unwrap_or_default()
}

pub fn ended(job: u64) {
    book().ended(job);
}

pub fn clear() {
    book().clear();
}

/// Longest page words quoted in a stop message.
const MAX_SHOWN: usize = 80;

/// The refusal Claude gets. `why`: Iron's reason; `what`: the control's words and the amount, if
/// the page shows them (page text: cleaned and cut here). `outside`: an agent.sock client, which has
/// no Iron chat.
pub fn message(host: &str, why: &str, what: &[String], outside: bool) -> String {
    let shown: Vec<String> = what.iter().map(|s| crate::confirm::clean(s, MAX_SHOWN)).filter(|s| !s.is_empty()).collect();
    let seen = if shown.is_empty() { String::new() } else { format!(" The page shows: \"{}\".", shown.join("\", \"")) };
    let next = if outside {
        "Iron does not pay for outside clients: if the user wants it, they press it themselves in Iron."
    } else {
        "If the user clearly says yes, Iron lets your next run pay on this site."
    };
    format!("Payment stop: this looks like paying on {host} ({why}), so Iron did not act.{seen} Stop now and ask the user in the chat before paying: say what you were about to buy and the amount. Do not try another way to pay. {next}")
}

/// What Claude is told at the start of the run an allowance came with (an Iron tag, never page text).
/// `hosts`: the hosts the earlier run already paid on with the user's yes, then the stop's own (last).
pub fn note(hosts: &[String]) -> String {
    let stop = crate::claude::escape(hosts.last().map_or("", String::as_str));
    let sites = crate::claude::escape(&hosts.join(", "));
    format!("<iron_payment_answer>In your last run Iron stopped a payment on {stop} and you asked the user. The question below is the user's answer. Go ahead with that payment only if the user clearly said yes; otherwise do not pay. For this run Iron lets payments through on {sites} only, so pay only for what the user agreed to.</iron_payment_answer>\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowance_lasts_the_run_on_the_same_host_after_a_message() {
        let mut b = Book::default();
        // Chat 7, job 1: a stop on shop.test.
        assert!(!b.pay(1, 7, "shop.test"));
        b.ended(1);
        // The user's next message: job 2 may pay on shop.test for the whole run.
        assert_eq!(b.next_run(7, 2, false), Some(vec!["shop.test".to_string()]));
        assert!(!b.pay(2, 7, "other.test"), "not for another host");
        // The miss on other.test recorded a new stop, but the shop.test allowance still stands.
        assert!(b.pay(2, 7, "shop.test") && b.pay(2, 7, "shop.test"), "again and again in the same run");
        assert!(!b.pay(3, 7, "shop.test"), "not for another job");
        b.ended(2);
        assert!(!b.pay(2, 7, "shop.test"), "gone when the run ends");
    }

    // Round 3: only hosts the run really paid on carry; a later stop never replaces the first.
    #[test]
    fn only_used_hosts_carry_and_the_first_stop_stays() {
        let mut b = Book::default();
        assert!(!b.pay(1, 7, "shop.test"));
        b.ended(1);
        b.next_run(7, 2, false);
        // Job 2 holds shop.test but never pays there; its stop on pay.test carries nothing.
        assert!(!b.pay(2, 7, "pay.test"));
        assert!(!b.pay(2, 7, "late.test"), "a later stop in the same run");
        b.ended(2);
        assert_eq!(b.next_run(7, 3, false), Some(vec!["pay.test".to_string()]), "the first stop, nothing unused");
    }

    // Round 2: a purchase over two sites. A, yes, B (another stop), yes: the next run pays on both,
    // and a third site still stops.
    #[test]
    fn a_second_site_adds_to_the_allowance() {
        let mut b = Book::default();
        assert!(!b.pay(1, 7, "shop.test"));
        b.ended(1);
        b.next_run(7, 2, false);
        assert!(b.pay(2, 7, "shop.test"));
        assert!(!b.pay(2, 7, "pay.test"), "the payment host has its own stop");
        b.ended(2);
        assert_eq!(b.next_run(7, 3, false), Some(vec!["shop.test".to_string(), "pay.test".to_string()]));
        assert!(b.pay(3, 7, "shop.test") && b.pay(3, 7, "pay.test"), "both sites, each with its own yes");
        assert!(!b.pay(3, 7, "other.test"), "a third site stops");
        b.ended(3);
        // That miss carried both in; without a message nothing is allowed.
        assert!(!b.pay(4, 7, "shop.test"), "another job has nothing");
    }

    // The user's Stop drops a recorded stop; outside clients never have one.
    #[test]
    fn stop_forgets_and_outside_never_pays() {
        let mut b = Book::default();
        assert!(!b.pay(1, 7, "shop.test"));
        assert!(!b.pay(0, 0, "shop.test"), "never for an outside client");
        b.forget(7);
        assert_eq!(b.next_run(7, 3, false), None, "Stop is never a yes");
    }

    #[test]
    fn no_allowance_without_a_stop() {
        let mut b = Book::default();
        assert_eq!(b.next_run(7, 2, false), None);
        assert!(!b.pay(2, 7, "shop.test"));
    }

    #[test]
    fn next_message_takes_the_record() {
        let mut b = Book::default();
        assert!(!b.pay(1, 7, "shop.test"));
        // Another chat's message does not take it.
        assert_eq!(b.next_run(8, 2, false), None);
        assert_eq!(b.next_run(7, 3, false), Some(vec!["shop.test".to_string()]));
        b.ended(3);
        // Used or not, it is gone: the message after that gets nothing.
        assert_eq!(b.next_run(7, 4, false), None);
        assert!(!b.pay(4, 7, "shop.test"));
    }

    #[test]
    fn new_chat_stop_and_outside_get_none() {
        let mut b = Book::default();
        assert!(!b.pay(1, 7, "shop.test"));
        assert_eq!(b.next_run(7, 2, true), None, "New chat drops it");
        assert!(!b.pay(2, 7, "shop.test"));
        assert!(!b.pay(2, 7, "shop.test"));
        b.clear();
        assert_eq!(b.next_run(7, 3, false), None, "Stop drops it");
        // An outside client (job 0) records nothing and never pays.
        assert!(!b.pay(0, 0, "shop.test"));
        assert_eq!(b.next_run(0, 5, false), None);
    }

    #[test]
    fn message_names_the_stop() {
        let m = message("shop.test", "word: \"pay\"", &["Pay $40".into(), "\u{202e}x".into()], false);
        assert!(m.starts_with("Payment stop") && m.contains("shop.test") && m.contains("Pay $40") && m.contains("ask the user in the chat"));
        assert!(!m.contains('\u{202e}'), "page words are cleaned");
        assert!(message("shop.test", "x", &[], true).contains("outside clients"));
        assert!(!m.contains('\u{2014}'), "no em dash");
        assert!(note(&["a<b".into()]).contains("a&lt;b"));
        let n = note(&["shop.test".into(), "pay.test".into()]);
        assert!(n.contains("stopped a payment on pay.test and") && n.contains("through on shop.test, pay.test only"), "{n}");
    }
}
