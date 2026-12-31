//! `Engine`: conversations grouped by sender (`nimbra_core::grouping`): the groups among the
//! rows an app lists, and a sender's older conversations.

use std::collections::HashMap;

use nimbra_core::grouping;
use nimbra_core::listing::Row;

use crate::engine::{Engine, locked};
use crate::error::Result;
use crate::types::*;

/// The conversations with one person or service, which share a row.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct SenderGroup {
    /// The address they are all with, in lower case.
    pub sender: String,
    /// Two or more, in the order of the list.
    pub threads: Vec<ThreadRow>,
}

/// Which conversations a group counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, uniffi::Record)]
pub struct GroupOptions {
    /// Only the unread ones (the Unread filter).
    #[uniffi(default = false)]
    pub unread_only: bool,
    /// Not the starred ones, which keep rows of their own (Starred first).
    #[uniffi(default = false)]
    pub starred_apart: bool,
}

impl From<GroupOptions> for grouping::GroupOptions {
    fn from(options: GroupOptions) -> Self {
        Self {
            unread_only: options.unread_only,
            starred_apart: options.starred_apart,
        }
    }
}

#[uniffi::export]
impl Engine {
    /// The groups of two or more among the `rows` the app lists in `mailbox`, in the order of
    /// each group's first: the rows whose every address, the account's own and its aliases
    /// aside, is the same one. A row whose sender is forged (`Authenticity::Fail`) is in
    /// none. `account_id`: the list's account, `None` where the rows name theirs
    /// (`ThreadRow::account_id`, All inboxes). An inbox, a label, All Mail, Done, Trash and
    /// Spam have groups, other mailboxes none. Call it when the list changes, not for each
    /// time it is drawn. Memory only.
    pub fn sender_groups(
        &self,
        account_id: Option<String>,
        mailbox: Mailbox,
        options: GroupOptions,
        rows: Vec<ThreadRow>,
    ) -> Vec<SenderGroup> {
        if !grouping::groups_senders(mailbox.view().0) {
            return Vec::new();
        }
        let own = self.own_addresses();
        let options = grouping::GroupOptions::from(options);
        let entries = rows.into_iter().filter_map(|row| {
            if !options.takes(row.unread, row.starred) {
                return None;
            }
            // The same email in several accounts may be written to each of them.
            let copies = row.copies.iter().map(|copy| &copy.account_id);
            let accounts = row.account_id.iter().chain(&account_id).take(1);
            let own: Vec<String> = accounts
                .chain(copies)
                .filter_map(|account| own.get(account))
                .flatten()
                .cloned()
                .collect();
            Some((entry_of(&row, &own)?, row))
        });
        grouping::groups(entries)
            .into_iter()
            .map(|(sender, threads)| SenderGroup { sender, threads })
            .collect()
    }

    /// A page of an account's conversations with `address` in `mailbox`, newest first, to add
    /// to an open group: up to 30, found by the server's search and only those the group
    /// takes, each with its `account_id`. With `Preferences::conversations` off, messages
    /// one by one. `page` is the last `next_page`, `None` for the first. A page may be empty
    /// with a `next_page` after it: ask for that one once the user scrolls on. Some may be
    /// listed already. Not kept on the device. An address that is not one, and a mailbox
    /// that has no groups, find nothing. Network.
    pub fn sender_threads(
        &self,
        account_id: String,
        mailbox: Mailbox,
        address: String,
        unread_only: bool,
        page: Option<String>,
    ) -> Result<ThreadPage> {
        let open = self.connect(&account_id)?;
        let (view, label_id) = mailbox.view();
        let label = match label_id {
            Some(id) => open.client.labels()?.into_iter().find(|l| l.id == id),
            None => None,
        };
        let own = self.own_addresses().remove(&account_id).unwrap_or_default();
        let of = grouping::OfSender {
            view,
            label_id,
            label_name: label.as_ref().map(|label| label.name.as_str()),
            address: &address,
            own: &own,
            unread_only,
            messages: !locked(&self.settings).conversations,
        };
        let page = page.as_deref().filter(|page| !page.is_empty());
        let (found, next_page) = self.judged(&open, || {
            grouping::sender_page(&*open.client, &open.store, &of, page)
        })?;
        let rows: Vec<Row> = found
            .into_iter()
            .map(|summary| Row {
                account: Some(account_id.clone()),
                ..Row::listed(summary, view)
            })
            .collect();
        Ok(ThreadPage {
            threads: self.rows_in(Some(&account_id), view, &rows),
            next_page,
        })
    }
}

impl Engine {
    /// Each account's addresses, its own and its aliases, by its id. Memory only.
    fn own_addresses(&self) -> HashMap<String, Vec<String>> {
        let settings = locked(&self.settings);
        let accounts = settings.accounts.iter();
        accounts
            .map(|account| {
                let own = account.addresses().into_iter().map(String::from);
                (account.id.clone(), own.collect())
            })
            .collect()
    }
}

/// Whom a row's conversation is with, as `grouping::entry_of` tells it from the whole row.
fn entry_of(row: &ThreadRow, own: &[String]) -> Option<String> {
    let messages = row.message_count as usize;
    if row.authenticity == Authenticity::Fail
        || !grouping::names_everyone(row.senders.len(), messages, row.written_to.len())
    {
        return None;
    }
    let senders = row.senders.iter().map(|p| p.address.as_str());
    let recipients = row.recipients.iter().map(|p| p.address.as_str());
    grouping::entry_among(
        row.sender_address.as_deref().into_iter().chain(senders),
        recipients.chain(row.written_to.iter().map(String::as_str)),
        own,
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use nimbra_core::mail::{self, Summary};
    use nimbra_core::settings::{Alias, Settings};
    use nimbra_core::store::Store;
    use nimbra_core::testing::Fake;

    use super::*;
    use crate::engine::Open;
    use crate::engine::tests::{engine_over, imap_account};

    const INBOX: &[&str] = &["INBOX"];
    const ANA: &str = "ana@example.org";
    const BEN: &str = "ben@example.org";

    /// An engine of its own with an account for each of `emails`, and their ids.
    fn engine_with(emails: &[&str], settings: Settings) -> (Engine, Vec<Arc<Fake>>, Vec<String>) {
        let ids: Vec<String> = emails
            .iter()
            .map(|_| mail::new_account_id().unwrap())
            .collect();
        let accounts = ids.iter().zip(emails);
        let engine = engine_over(Settings {
            accounts: accounts
                .map(|(id, email)| imap_account(id, email))
                .collect(),
            ..settings
        });
        let mut fakes = Vec::new();
        for (id, email) in ids.iter().zip(emails) {
            let fake = Fake::new(email);
            let open = Open {
                client: fake.clone(),
                store: Arc::new(Store::temp()),
                shown_again: Default::default(),
            };
            locked(&engine.open).insert(id.clone(), Arc::new(open));
            fakes.push(fake);
        }
        (engine, fakes, ids)
    }

    fn one_account() -> (Engine, Arc<Fake>, String) {
        let (engine, mut fakes, mut ids) = engine_with(&["me@example.com"], Settings::default());
        (engine, fakes.remove(0), ids.remove(0))
    }

    fn from(id: &str, address: &str, labels: &[&str], at: i64) -> Summary {
        let mut summary = Fake::thread(id, labels, at);
        summary.sender_address = address.into();
        summary.senders = vec![address.into()];
        summary.people = vec![mail::Met {
            from: mail::Person {
                name: String::new(),
                address: address.into(),
            },
            ..mail::Met::default()
        }];
        summary
    }

    /// A conversation with a message from `from`, written to `to`.
    fn written(id: &str, from: &str, to: &str, at: i64) -> Summary {
        let person = |address: &str| mail::Person {
            name: String::new(),
            address: address.into(),
        };
        let mut summary = self::from(id, from, INBOX, at);
        summary.people = vec![mail::Met {
            from: person(from),
            to: vec![person(to)],
            ..mail::Met::default()
        }];
        summary
    }

    /// A row of All inboxes, in `account`.
    fn row(account: &str, summary: Summary) -> ThreadRow {
        ThreadRow {
            account_id: Some(account.to_string()),
            ..ThreadRow::from(&summary)
        }
    }

    fn ids(groups: &[SenderGroup]) -> Vec<(&str, Vec<&str>)> {
        groups
            .iter()
            .map(|g| {
                let threads = g.threads.iter().map(|t| t.id.as_str()).collect();
                (g.sender.as_str(), threads)
            })
            .collect()
    }

    fn all_inboxes(engine: &Engine, rows: Vec<ThreadRow>) -> Vec<SenderGroup> {
        engine.sender_groups(None, Mailbox::Inbox, GroupOptions::default(), rows)
    }

    #[test]
    fn rows_of_two_accounts_share_a_group() {
        let (engine, _, accounts) =
            engine_with(&["one@example.com", "two@example.com"], Settings::default());
        let rows = vec![
            row(&accounts[0], written("a", ANA, "one@example.com", 4)),
            row(&accounts[1], written("b", BEN, "two@example.com", 3)),
            row(&accounts[1], written("c", ANA, "two@example.com", 2)),
            // The other account's address is someone else in this one.
            row(&accounts[0], written("d", ANA, "two@example.com", 1)),
        ];
        assert_eq!(ids(&all_inboxes(&engine, rows)), [(ANA, vec!["a", "c"])]);
        // One account's list does not name it in its rows.
        let rows = ["x", "y"].map(|id| ThreadRow::from(&written(id, ANA, "one@example.com", 1)));
        let found = engine.sender_groups(
            Some(accounts[0].clone()),
            Mailbox::Inbox,
            GroupOptions::default(),
            rows.to_vec(),
        );
        assert_eq!(ids(&found), [(ANA, vec!["x", "y"])]);
    }

    #[test]
    fn a_copy_in_two_accounts_counts_once() {
        let settings = Settings {
            deduplicate_mail: true,
            ..Settings::default()
        };
        let (engine, _, accounts) = engine_with(&["one@example.com", "two@example.com"], settings);
        let copy = |id: &str| {
            let mut summary = from(id, ANA, INBOX, 30);
            summary.authenticity = mail::Authenticity::Pass;
            summary.message_ids = vec!["<same@example.org>".into()];
            summary
        };
        let copies = vec![
            row(&accounts[0], copy("here")),
            row(&accounts[1], copy("there")),
        ];
        let shown = engine.combine_rows(Mailbox::Inbox, copies.clone()).threads;
        assert!(
            all_inboxes(&engine, shown).is_empty(),
            "one email is no group"
        );
        let mut rows = copies;
        rows.push(row(&accounts[1], from("other", ANA, INBOX, 10)));
        let shown = engine.combine_rows(Mailbox::Inbox, rows).threads;
        let found = all_inboxes(&engine, shown);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].threads.len(), 2);
        assert_eq!(found[0].threads[0].copies.len(), 2);
    }

    #[test]
    fn a_copy_written_to_both_accounts_is_the_senders() {
        let settings = Settings {
            deduplicate_mail: true,
            ..Settings::default()
        };
        let (engine, _, accounts) = engine_with(&["one@example.com", "two@example.com"], settings);
        let copy = |id: &str| {
            let mut summary = written(id, ANA, "one@example.com", 30);
            let two = written(id, ANA, "two@example.com", 30);
            summary.people.extend(two.people);
            summary.authenticity = mail::Authenticity::Pass;
            summary.message_ids = vec!["<same@example.org>".into()];
            summary
        };
        let rows = vec![
            row(&accounts[0], copy("here")),
            row(&accounts[1], copy("there")),
            row(&accounts[0], written("other", ANA, "one@example.com", 10)),
        ];
        let shown = engine.combine_rows(Mailbox::Inbox, rows).threads;
        assert_eq!(shown[0].copies.len(), 2);
        let found = all_inboxes(&engine, shown);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].threads.len(), 2);
    }

    #[test]
    fn starred_apart_and_unread_only_leave_rows_out() {
        let (engine, _, id) = one_account();
        let listed: [(&str, &str, &[&str]); 5] = [
            ("a1", ANA, &["INBOX", "UNREAD"]),
            ("a2", ANA, &["INBOX", "UNREAD", "STARRED"]),
            ("a3", ANA, INBOX),
            ("b1", BEN, &["INBOX", "UNREAD"]),
            ("b2", BEN, INBOX),
        ];
        let rows: Vec<ThreadRow> = listed
            .map(|(thread, address, labels)| row(&id, from(thread, address, labels, 1)))
            .to_vec();
        let with = |unread_only, starred_apart| {
            let options = GroupOptions {
                unread_only,
                starred_apart,
            };
            engine.sender_groups(None, Mailbox::Inbox, options, rows.clone())
        };
        assert_eq!(ids(&with(true, false)), [(ANA, vec!["a1", "a2"])]);
        assert_eq!(
            ids(&with(false, true)),
            [(ANA, vec!["a1", "a3"]), (BEN, vec!["b1", "b2"])]
        );
        assert!(with(true, true).is_empty());
    }

    #[test]
    fn sent_has_no_groups() {
        let (engine, _, id) = one_account();
        let rows = ["a", "b"].map(|t| row(&id, from(t, ANA, &["SENT"], 1)));
        let groups =
            |mailbox| engine.sender_groups(None, mailbox, GroupOptions::default(), rows.to_vec());
        assert!(groups(Mailbox::Sent).is_empty());
        assert_eq!(groups(Mailbox::Trash).len(), 1);
    }

    #[test]
    fn an_alias_is_the_accounts_own() {
        let (engine, _, id) = one_account();
        let rows: Vec<ThreadRow> = ["Hello@Work.example", "me+shop@example.com"]
            .iter()
            .map(|to| row(&id, written(to, ANA, to, 1)))
            .collect();
        assert!(all_inboxes(&engine, rows.clone()).is_empty());
        locked(&engine.settings).accounts[0].aliases.push(Alias {
            address: "hello@work.example".into(),
            ..Alias::default()
        });
        assert_eq!(all_inboxes(&engine, rows).len(), 1);
    }

    #[test]
    fn a_forged_row_stays_out() {
        let (engine, _, id) = one_account();
        let mut rows: Vec<ThreadRow> = ["a", "b", "forged"]
            .map(|t| row(&id, from(t, ANA, INBOX, 1)))
            .to_vec();
        rows[2].authenticity = Authenticity::Fail;
        assert_eq!(ids(&all_inboxes(&engine, rows)), [(ANA, vec!["a", "b"])]);
    }

    #[test]
    fn someone_on_an_old_message_and_a_full_list_stay_out() {
        let (engine, _, id) = one_account();
        let mut rows: Vec<ThreadRow> = ["a", "b", "third", "full"]
            .map(|t| row(&id, written(t, ANA, "me@example.com", 1)))
            .to_vec();
        assert_eq!(rows[0].written_to, ["me@example.com"]);
        rows[2].written_to.push(BEN.into());
        rows[3].written_to = (0..10).map(|n| format!("me+{n}@example.com")).collect();
        assert_eq!(ids(&all_inboxes(&engine, rows)), [(ANA, vec!["a", "b"])]);
    }

    #[test]
    fn a_row_that_may_lack_someone_stays_out() {
        let (engine, _, id) = one_account();
        let mut rows: Vec<ThreadRow> = ["a", "b", "old", "unlisted", "bcc"]
            .map(|t| row(&id, written(t, ANA, "me@example.com", 1)))
            .to_vec();
        // Kept before rows knew their people.
        rows[2].senders.clear();
        rows[2].recipients.clear();
        rows[2].written_to.clear();
        // Kept before rows knew everyone written to.
        rows[3].written_to.clear();
        rows[3].message_count = 2;
        // Sent to me in Bcc.
        rows[4].recipients.clear();
        rows[4].written_to.clear();
        assert_eq!(
            ids(&all_inboxes(&engine, rows)),
            [(ANA, vec!["a", "b", "bcc"])]
        );
    }

    /// Adds a conversation from Ana that the search `words` finds: the fake finds one by
    /// its subject.
    fn findable(fake: &Fake, id: &str, words: &str, labels: &[&str], at: i64) {
        let mut summary = from(id, ANA, labels, at);
        summary.subject = words.into();
        fake.add(summary);
    }

    #[test]
    fn older_conversations_come_with_their_account() {
        let (engine, fake, id) = one_account();
        for n in 0..40 {
            let words = "with:ana@example.org in:inbox";
            findable(&fake, &format!("t{n}"), words, INBOX, 100 - n);
        }
        let page = |page: Option<String>| {
            engine
                .sender_threads(id.clone(), Mailbox::Inbox, ANA.into(), false, page)
                .unwrap()
        };
        let first = page(None);
        assert_eq!(first.threads.len(), 30);
        assert!(
            first
                .threads
                .iter()
                .all(|t| t.account_id.as_ref() == Some(&id))
        );
        assert_eq!(first.next_page.as_deref(), Some("30"));
        let rest = page(first.next_page);
        assert_eq!((rest.threads.len(), rest.next_page), (10, None));
        assert_eq!(rest.threads[0].id, "t30");
    }

    #[test]
    fn conversations_off_gives_messages() {
        let (engine, fake, id) = one_account();
        for (message, at) in [("m1", 1), ("m2", 2)] {
            fake.add_message("t", message, INBOX, at);
        }
        for message in locked(&fake.messages).iter_mut() {
            message.subject = "with:ana@example.org in:inbox".into();
            message.sender_address = ANA.into();
            message.people = from(&message.id, ANA, INBOX, 1).people;
        }
        locked(&engine.settings).conversations = false;
        let page = engine
            .sender_threads(id, Mailbox::Inbox, ANA.into(), false, None)
            .unwrap();
        let keys: Vec<_> = page
            .threads
            .iter()
            .map(|t| t.message_key.as_deref())
            .collect();
        assert_eq!(keys, [Some("m2"), Some("m1")]);
    }

    #[test]
    fn a_label_is_searched_by_its_name() {
        let (engine, fake, id) = one_account();
        locked(&fake.labels).push(mail::Label::new("L1", "Work/My team"));
        let words = "with:ana@example.org in:\"Work/My team\"";
        findable(&fake, "in", words, &["L1"], 2);
        findable(&fake, "elsewhere", words, INBOX, 1);
        let mailbox = Mailbox::Label { id: "L1".into() };
        let page = engine
            .sender_threads(id, mailbox, ANA.into(), false, None)
            .unwrap();
        assert_eq!(page.threads.len(), 1);
        assert_eq!(page.threads[0].id, "in");
    }
}
