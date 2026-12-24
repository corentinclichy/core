//! The Screener: with it on, the first mail from someone the user does not know waits to be
//! answered instead of showing in an inbox or notifying. Yes lets the sender in from then on
//! (`allow`); No blocks them (`blocking::block`).
//!
//! - Waiting mail is not moved: it stays in the inbox on the server, and only inbox lists
//!   here leave it out (`blocking::Screen`). Nothing is lost when Nimbra is closed, and
//!   turned off, everything shows again.
//! - A sender is known when the user wrote to them, saved them as a contact, let them in, or
//!   had mail from them before the Screener was turned on. The last is asked of the server
//!   (a search), once for each new sender.
//! - A conversation the user wrote in, or with someone known in it, never waits.
//! - A sender not looked up yet (offline, or the search failed) waits too: their mail is in
//!   the Screener, never nowhere, and is looked up again at the next check.
//! - Each account has its own, kept in its store on this device.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::listing::Row;
use crate::mail::{self, Client, Summary, View};
use crate::store::Store;

const KEY: &str = "screener";
/// A page of the inbox, as `check` reads it.
const INBOX_PAGE: usize = 100;
/// How deep into the inbox `check` looks for waiting mail at most.
const INBOX_MOST: usize = 300;
/// How many of a sender's threads are looked at for mail from before.
const FOUND_MOST: usize = 25;

/// What an account's Screener keeps.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Gate {
    pub on: bool,
    /// When it was turned on (ms since the epoch): mail from before never waits.
    pub since_ms: i64,
    /// Senders let in or found to be known: bare addresses, lowercase.
    pub known: BTreeSet<String>,
    /// Senders looked up and not known: not searched for again.
    pub strangers: BTreeSet<String>,
    /// Threads whose latest sender is not known, but someone else in them is.
    pub passed: BTreeSet<String>,
    /// The threads waiting, as last listed.
    pub waiting: Vec<Row>,
}

/// The account's Screener. Blocking (disk).
pub fn load(store: &Store) -> Gate {
    store.load(KEY).unwrap_or_default()
}

/// Turns the account's Screener on from `now_ms`, or off: then nothing waits any more. The
/// senders let in are kept for the next time. Blocking (disk).
pub fn set_on(store: &Store, on: bool, now_ms: i64) -> Result<()> {
    store.update(KEY, |gate: &mut Gate| {
        if gate.on == on {
            return;
        }
        gate.on = on;
        gate.since_ms = now_ms;
        gate.strangers.clear();
        gate.passed.clear();
        gate.waiting.clear();
    })?;
    Ok(())
}

/// Lets a sender in, now and from now on. Blocking (disk).
pub fn allow(store: &Store, address: &str) -> Result<()> {
    let address = bare(address);
    store.update(KEY, |gate: &mut Gate| {
        gate.strangers.remove(&address);
        gate.waiting
            .retain(|row| bare(&row.sender_address) != address);
        gate.known.insert(address);
    })?;
    Ok(())
}

/// Undoes an answer: the sender is asked about again (their mail waits again at the next
/// `check`). Blocking (disk).
pub fn ask_again(store: &Store, address: &str) -> Result<()> {
    let address = bare(address);
    store.update(KEY, |gate: &mut Gate| {
        gate.known.remove(&address);
        gate.strangers.insert(address);
    })?;
    Ok(())
}

/// The app's saved contacts: whether one has an address (lowercase). Set once, at launch.
static SAVED: OnceLock<fn(&str) -> bool> = OnceLock::new();

pub fn set_saved_contacts(has: fn(&str) -> bool) {
    let _ = SAVED.set(has);
}

fn bare(address: &str) -> String {
    mail::address_of(address).trim().to_lowercase()
}

fn has(labels: &[String], label: &str) -> bool {
    labels.iter().any(|l| l == label)
}

impl Gate {
    /// Whether a thread waits, by what is known now.
    pub fn holds(&self, thread: &Summary) -> bool {
        self.holds_latest(thread) && !thread.senders.iter().any(|s| self.known.contains(s))
    }

    /// `holds` by its latest sender alone, as its row is judged.
    fn holds_latest(&self, thread: &Summary) -> bool {
        self.on
            && has(&thread.labels, "INBOX")
            && !thread.message_labels.iter().any(|l| has(l, "SENT"))
            && self.holds_from(&thread.id, &thread.sender_address, thread.timestamp_ms)
    }

    /// Whether a list row's thread waits (`holds`; a row does not name every sender, so a
    /// thread let through for another of them is in `passed`).
    pub fn holds_row(&self, row: &Row) -> bool {
        self.on
            && has(&row.labels, "INBOX")
            && !has(&row.labels, "SENT")
            && row.id.as_deref().is_some_and(|id| {
                self.holds_from(
                    id,
                    &row.sender_address,
                    row.newest_ms.unwrap_or(row.timestamp_ms),
                )
            })
    }

    fn holds_from(&self, id: &str, sender: &str, at: i64) -> bool {
        let sender = bare(sender);
        at > self.since_ms
            && mail::is_address(&sender)
            && !self.known.contains(&sender)
            && !self.passed.contains(mail::thread_of_row(id))
    }

    /// The unread threads waiting that `view` would count.
    pub fn unread(&self, view: View) -> u32 {
        let count = self
            .waiting
            .iter()
            .filter(|row| row.unread && view.holds(&row.labels, None) == Some(true))
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    /// Puts a thread among those waiting, or its new row in place of the old.
    fn wait(&mut self, thread: &Summary) {
        self.leave(&thread.id);
        self.waiting.push(Row::from_summary(thread.clone()));
        self.waiting
            .sort_by_key(|row| std::cmp::Reverse(row.timestamp_ms));
    }

    fn leave(&mut self, id: &str) {
        self.waiting.retain(|row| row.id.as_deref() != Some(id));
    }
}

/// Whether the sender is known; an error when the server could not say. Blocking (network:
/// two searches at most).
fn is_known(client: &Client, store: &Store, since_ms: i64, address: &str) -> Result<bool> {
    let wrote = client.contacts().is_some_and(|c| c.wrote_to(address));
    if wrote
        || SAVED.get().is_some_and(|has| has(address))
        || crate::blocking::load(store)
            .unblocked
            .iter()
            .any(|s| s == address)
    {
        return Ok(true);
    }
    let kept = |t: &&Summary| !has(&t.labels, "SPAM") && !has(&t.labels, "TRASH");
    let search = |words: String| client.threads_page(View::Search, Some(&words), FOUND_MOST, None);
    let (from, _) = search(format!("from:{address}"))?;
    if from
        .iter()
        .filter(kept)
        .any(|t| t.timestamp_ms <= since_ms && t.senders.iter().any(|s| s == address))
    {
        return Ok(true);
    }
    let (to, _) = search(format!("to:{address}"))?;
    Ok(to
        .iter()
        .filter(kept)
        .any(|t| t.message_labels.iter().any(|l| has(l, "SENT"))))
}

/// Looks up the senders of `threads` not looked up yet, and keeps which of the threads wait.
/// To call with what the server just listed, before the list is screened
/// (`blocking::Screen`). Nothing is asked while the Screener is off. Blocking (network).
pub fn judge(client: &Client, store: &Store, threads: &[Summary]) {
    let gate = load(store);
    if !gate.on || threads.is_empty() {
        return;
    }
    let own = client.profile().ok().map(|(email, _)| bare(&email));
    // What is learnt goes in as it is found: the next thread may be from the same sender.
    let mut seen = gate.clone();
    let mut known = BTreeSet::new();
    let mut strangers = BTreeSet::new();
    let mut passed = BTreeSet::new();
    for thread in threads.iter().filter(|t| gate.holds_latest(t)) {
        if thread.senders.iter().any(|s| gate.known.contains(s)) {
            passed.insert(thread.id.clone());
            continue;
        }
        let mut senders = thread.senders.clone();
        senders.push(bare(&thread.sender_address));
        for sender in senders {
            if seen.known.contains(&sender) || !mail::is_address(&sender) {
                continue;
            }
            // Let in by a contact saved, or mail written, since they were looked up.
            let found = if own.as_deref() == Some(sender.as_str()) {
                Ok(true)
            } else if seen.strangers.contains(&sender) {
                Ok(client.contacts().is_some_and(|c| c.wrote_to(&sender))
                    || SAVED.get().is_some_and(|has| has(&sender)))
            } else {
                is_known(client, store, gate.since_ms, &sender)
            };
            match found {
                Ok(true) => {
                    seen.known.insert(sender.clone());
                    strangers.remove(&sender);
                    known.insert(sender);
                }
                Ok(false) => {
                    seen.strangers.insert(sender.clone());
                    strangers.insert(sender);
                }
                Err(_) => {}
            }
        }
        if !seen.known.contains(&bare(&thread.sender_address))
            && thread.senders.iter().any(|s| seen.known.contains(s))
        {
            passed.insert(thread.id.clone());
        }
    }
    let saved = store.update(KEY, |gate: &mut Gate| {
        // Answered meanwhile: the answer stands.
        strangers.retain(|s| !gate.known.contains(s));
        gate.strangers.retain(|s| !known.contains(s));
        gate.strangers.extend(strangers);
        gate.known.extend(known);
        gate.passed.extend(passed);
        for thread in threads {
            // A message listed on its own is not a conversation's row: `check` lists those.
            if mail::is_message_row(&thread.id) {
                continue;
            }
            if gate.holds(thread) {
                gate.wait(thread);
            } else {
                gate.leave(&thread.id);
            }
        }
        let gate_now = gate.clone();
        gate.waiting.retain(|row| gate_now.holds_row(row));
    });
    if saved.is_err() {
        eprintln!("nimbra: could not save the Screener");
    }
}

/// `judge` for rows already made of what the server listed (a page of `view`, before it is
/// screened): the threads of those that would be hidden without being among the ones
/// waiting are read. A page of the inbox also says which threads wait no more, moved or
/// deleted elsewhere, and which are read. Blocking (network, only for new threads).
pub fn judge_rows<T: AsRef<Row>>(client: &Client, store: &Store, view: View, rows: &[T]) {
    let gate = load(store);
    if !gate.on {
        return;
    }
    let rows = || {
        rows.iter().filter_map(|row| {
            let row = row.as_ref();
            Some((mail::thread_of_row(row.id.as_deref()?), row))
        })
    };
    // Conversations only: a message listed on its own does not say when its thread is.
    let times = || {
        rows()
            .filter(|(id, row)| row.id.as_deref() == Some(id))
            .map(|(_, row)| row.timestamp_ms)
    };
    if view.base() == View::Inbox
        && let (Some(oldest), Some(newest)) = (times().min(), times().max())
    {
        let settled = |waiting: &mut Vec<Row>| {
            waiting.retain_mut(|w| {
                let listed = rows().find(|(id, _)| w.id.as_deref() == Some(id));
                if let Some((_, row)) = listed {
                    w.unread = row.unread;
                }
                listed.is_some() || w.timestamp_ms <= oldest || w.timestamp_ms > newest
            });
        };
        let mut after = gate.waiting.clone();
        settled(&mut after);
        let differs = after.len() != gate.waiting.len()
            || after
                .iter()
                .zip(&gate.waiting)
                .any(|(a, b)| a.unread != b.unread);
        if differs {
            let _ = store.update(KEY, |gate: &mut Gate| settled(&mut gate.waiting));
        }
    }
    let mut ids: Vec<String> = Vec::new();
    for (id, _) in rows().filter(|(_, row)| gate.holds_row(row)) {
        if !gate.waiting.iter().any(|w| w.id.as_deref() == Some(id))
            && !ids.iter().any(|known| known == id)
        {
            ids.push(id.to_string());
        }
    }
    if ids.is_empty() {
        return;
    }
    if let Ok(threads) = client.summaries(&ids, false) {
        judge(
            client,
            store,
            &threads.into_iter().flatten().collect::<Vec<_>>(),
        );
    }
}

/// The threads the change feed says are gone wait no more. Blocking (disk).
pub fn gone(store: &Store, ids: &[&str]) {
    let gate = load(store);
    let any = |gate: &Gate| {
        gate.waiting
            .iter()
            .any(|row| row.id.as_deref().is_some_and(|id| ids.contains(&id)))
    };
    if any(&gate) {
        let _ = store.update(KEY, |gate: &mut Gate| {
            ids.iter().for_each(|id| gate.leave(id));
        });
    }
}

/// Lists the inbox back to when the Screener was turned on (`INBOX_MOST` threads at most) and
/// keeps which threads wait, those answered or moved elsewhere gone. Blocking (network: one
/// list request a page, and `judge`).
pub fn check(client: &Client, store: &Store) {
    let gate = load(store);
    if !gate.on {
        return;
    }
    let mut threads: Vec<Summary> = Vec::new();
    let mut page: Option<String> = None;
    let mut whole = false;
    while threads.len() < INBOX_MOST {
        let Ok((listed, next)) =
            client.threads_page(View::Inbox, None, INBOX_PAGE, page.as_deref())
        else {
            return;
        };
        let older = listed.iter().any(|t| t.timestamp_ms <= gate.since_ms);
        let empty = listed.is_empty();
        threads.extend(listed);
        page = next;
        if older || empty || page.is_none() {
            whole = true;
            break;
        }
    }
    judge(client, store, &threads);
    if whole {
        let _ = store.update(KEY, |gate: &mut Gate| {
            gate.waiting.retain(|row| {
                threads
                    .iter()
                    .any(|t| row.id.as_deref() == Some(t.id.as_str()))
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocking::{self, Screen};
    use crate::testing::Fake;
    use std::sync::Arc;

    const SINCE: i64 = 100;

    fn account() -> (Arc<Fake>, Arc<Client>, Store) {
        let fake = Fake::new("me@example.com");
        let client: Arc<Client> = fake.clone();
        let store = Store::temp();
        set_on(&store, true, SINCE).unwrap();
        (fake, client, store)
    }

    fn waiting(store: &Store) -> Vec<String> {
        load(store)
            .waiting
            .into_iter()
            .filter_map(|r| r.id)
            .collect()
    }

    fn inbox(client: &Client, store: &Store) -> Vec<String> {
        let (mut threads, _) = client.threads_page(View::Inbox, None, 50, None).unwrap();
        judge(client, store, &threads);
        Screen::load(store).drop_threads(View::Inbox, &mut threads);
        threads.into_iter().map(|t| t.id).collect()
    }

    #[test]
    fn off_nothing_waits() {
        let (fake, client, store) = account();
        set_on(&store, false, 0).unwrap();
        fake.add(Fake::thread("new", &["INBOX", "UNREAD"], 200));
        assert_eq!(inbox(&*client, &store), ["new"]);
        assert!(waiting(&store).is_empty());
    }

    #[test]
    fn a_strangers_mail_waits_unmoved_and_does_not_notify() {
        let (fake, client, store) = account();
        fake.add(Fake::thread("old", &["INBOX"], 50));
        fake.add(Fake::thread("new", &["INBOX", "UNREAD"], 200));
        assert_eq!(inbox(&*client, &store), ["old"]);
        assert_eq!(waiting(&store), ["new"]);
        assert_eq!(load(&store).unread(View::Inbox), 1);
        assert!(blocking::screen(&*client, &store, vec!["new".into()]).is_empty());
        assert_eq!(fake.labels_of("new"), ["INBOX", "UNREAD"], "not moved");
        // Turned off, it is back.
        set_on(&store, false, 0).unwrap();
        assert_eq!(inbox(&*client, &store), ["new", "old"]);
    }

    #[test]
    fn someone_who_wrote_before_is_known() {
        let (fake, client, store) = account();
        let mut before = Fake::thread("before", &[], 50);
        before.senders = vec!["new@example.com".into()];
        // The fake finds words in the subject.
        before.subject = "from:new@example.com".into();
        fake.add(before.clone());
        fake.add(Fake::thread("new", &["INBOX", "UNREAD"], 200));
        assert_eq!(inbox(&*client, &store), ["new"]);
        assert_eq!(
            blocking::screen(&*client, &store, vec!["new".into()]),
            ["new"]
        );

        // Their mail in Spam does not make them known.
        let (fake, client, store) = account();
        before.labels = vec!["SPAM".into()];
        fake.add(before);
        fake.add(Fake::thread("new", &["INBOX"], 200));
        assert!(inbox(&*client, &store).is_empty());
    }

    #[test]
    fn someone_written_to_is_known() {
        let (fake, client, store) = account();
        let mut sent = Fake::thread("sent", &["SENT"], 50);
        sent.subject = "to:new@example.com".into();
        fake.add(sent);
        fake.add(Fake::thread("new", &["INBOX"], 200));
        assert_eq!(inbox(&*client, &store), ["new"]);
    }

    #[test]
    fn a_conversation_with_the_user_or_someone_known_never_waits() {
        let (fake, client, store) = account();
        fake.add_message("mine", "me", &["SENT"], 150);
        fake.add_message("mine", "stranger", &["INBOX"], 200);
        fake.add_message("shared", "ana", &["INBOX"], 150);
        fake.add_message("shared", "colleague", &["INBOX"], 210);
        allow(&store, "ana@example.com").unwrap();
        assert_eq!(inbox(&*client, &store), ["shared", "mine"]);
        // Its row, which names only the latest sender, stays too.
        let shared = client.summary("shared", false).unwrap();
        judge(&*client, &store, std::slice::from_ref(&shared));
        assert!(!load(&store).holds_row(&Row::from_summary(shared)));
    }

    #[test]
    fn yes_lets_the_sender_in_and_can_be_undone() {
        let (fake, client, store) = account();
        fake.add(Fake::thread("new", &["INBOX"], 200));
        inbox(&*client, &store);
        allow(&store, "New <NEW@example.com>").unwrap();
        assert!(waiting(&store).is_empty());
        assert_eq!(inbox(&*client, &store), ["new"]);
        ask_again(&store, "new@example.com").unwrap();
        assert!(inbox(&*client, &store).is_empty());
        assert_eq!(waiting(&store), ["new"]);
    }

    #[test]
    fn no_blocks_the_sender_and_unblocking_lets_them_in() {
        let (fake, client, store) = account();
        fake.add(Fake::thread("new", &["INBOX", "UNREAD"], 200));
        inbox(&*client, &store);
        let (label, moved) = blocking::block(&*client, &store, "new@example.com").unwrap();
        assert_eq!(moved, 1);
        assert_eq!(fake.labels_of("new"), std::slice::from_ref(&label));
        assert!(waiting(&store).is_empty());
        blocking::unblock(&*client, &store, "new@example.com", Some("new")).unwrap();
        assert_eq!(inbox(&*client, &store), ["new"]);
    }

    #[test]
    fn offline_a_new_sender_waits_until_they_can_be_looked_up() {
        let (fake, client, store) = account();
        let new = Fake::thread("new", &["INBOX"], 200);
        fake.add(new.clone());
        let mut before = Fake::thread("before", &[], 50);
        before.senders = vec!["new@example.com".into()];
        before.subject = "from:new@example.com".into();
        fake.add(before);
        fake.offline
            .store(true, std::sync::atomic::Ordering::SeqCst);
        judge(&*client, &store, &[new]);
        assert_eq!(waiting(&store), ["new"]);
        fake.offline
            .store(false, std::sync::atomic::Ordering::SeqCst);
        check(&*client, &store);
        assert!(waiting(&store).is_empty());
        assert_eq!(inbox(&*client, &store), ["new"]);
    }

    #[test]
    fn a_check_forgets_what_left_the_inbox() {
        let (fake, client, store) = account();
        fake.add(Fake::thread("new", &["INBOX"], 200));
        fake.add(Fake::thread("other", &["INBOX"], 210));
        check(&*client, &store);
        assert_eq!(waiting(&store), ["other", "new"]);
        fake.add(Fake::thread("new", &[], 200));
        check(&*client, &store);
        assert_eq!(waiting(&store), ["other"]);
        gone(&store, &["other"]);
        assert!(waiting(&store).is_empty());
    }

    #[test]
    fn a_page_of_the_inbox_says_what_waits_no_more() {
        let (fake, client, store) = account();
        for (id, at) in [("a", 200), ("b", 210), ("c", 220)] {
            fake.add(Fake::thread(id, &["INBOX", "UNREAD"], at));
        }
        let page = |client: &Client| -> Vec<Row> {
            let (threads, _) = client.threads_page(View::Inbox, None, 50, None).unwrap();
            threads.into_iter().map(Row::from_summary).collect()
        };
        judge_rows(&*client, &store, View::Inbox, &page(&*client));
        assert_eq!(waiting(&store), ["c", "b", "a"]);
        // Read, and archived, elsewhere.
        fake.add(Fake::thread("a", &["INBOX"], 200));
        fake.add(Fake::thread("b", &["UNREAD"], 210));
        judge_rows(&*client, &store, View::Primary, &[] as &[Row]);
        assert_eq!(
            waiting(&store).len(),
            3,
            "a tab does not list the whole inbox"
        );
        judge_rows(&*client, &store, View::Inbox, &page(&*client));
        assert_eq!(waiting(&store), ["c", "a"]);
        assert_eq!(load(&store).unread(View::Inbox), 1);
    }
}
