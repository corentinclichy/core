//! Which conversations share a row where mail is grouped by sender: those with one person
//! or service, and that sender's older ones on the server.

use std::collections::HashMap;

use crate::blocking::Screen;
use crate::listing::{PAGE, Row, inbox_like};
use crate::mail::{self, Authenticity, Cast, Summary, View};
use crate::mailstore::MailStore;
use crate::query::{Flag, Group, Place, Query, Term, What};
use crate::store::Store;

/// How many conversations of a mailbox are looked through for its groups, and at a time.
const LOOK_THROUGH: usize = 20_000;
const LOOK_PAGE: usize = 500;
/// How many pages of a search in a row may come to nothing before `sender_page` stops.
const EMPTY_PAGES: usize = 5;

/// Which conversations a group counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GroupOptions {
    /// Only the unread ones (the Unread filter).
    pub unread_only: bool,
    /// Not the starred ones, which keep rows of their own (Starred first).
    pub starred_apart: bool,
}

impl GroupOptions {
    /// Whether a conversation that is `unread` or `starred` can share a row.
    pub fn takes(&self, unread: bool, starred: bool) -> bool {
        (unread || !self.unread_only) && !(starred && self.starred_apart)
    }
}

/// Whether `view`'s senders are grouped: an inbox, a label or folder, All Mail, Done, Trash
/// and Spam, of one account or of every account.
pub fn groups_senders(view: View) -> bool {
    inbox_like(view)
        || matches!(
            view.base(),
            View::Label(_) | View::AllMail | View::Done | View::Trash | View::Spam
        )
}

/// Whether `address` is one of the account's `own`, in any case: also with a tag
/// (`me+shop@…` for `me@…`), and at Gmail with other dots in its name.
pub fn is_own(address: &str, own: &[String]) -> bool {
    let Some((name, domain)) = address.trim().rsplit_once('@') else {
        return false;
    };
    let untagged = name.split_once('+').map_or(name, |(name, _)| name);
    own.iter()
        .filter_map(|own| own.trim().rsplit_once('@'))
        .any(|(own_name, own_domain)| {
            let gmail = is_gmail(domain) && is_gmail(own_domain);
            let same = |name: &str| letters(name, gmail).eq(letters(own_name, gmail));
            (gmail || domain.eq_ignore_ascii_case(own_domain)) && (same(name) || same(untagged))
        })
}

/// Gmail's own domains, two names of one: dots in an address there change nothing.
fn is_gmail(domain: &str) -> bool {
    domain.eq_ignore_ascii_case("gmail.com") || domain.eq_ignore_ascii_case("googlemail.com")
}

/// An address's name to compare, in lower case, without its dots at Gmail.
fn letters(name: &str, gmail: bool) -> impl Iterator<Item = u8> {
    name.bytes()
        .filter(move |b| !(gmail && *b == b'.'))
        .map(|b| b.to_ascii_lowercase())
}

/// The one address among those who `wrote` and those `written_to`, the account's `own`
/// aside (`is_own`), in lower case. None with several, which keeps a row of its own, and
/// for mail to oneself. An address nobody reads (`noreply@…`) among those written to is no
/// one.
pub fn entry_among<'a>(
    wrote: impl IntoIterator<Item = &'a str>,
    written_to: impl IntoIterator<Item = &'a str>,
    own: &[String],
) -> Option<String> {
    let answered = written_to
        .into_iter()
        .filter(|address| !unanswerable(address.trim()));
    let mut one: Option<&str> = None;
    for address in wrote.into_iter().chain(answered) {
        let address = address.trim();
        if address.is_empty()
            || one.is_some_and(|one| one.eq_ignore_ascii_case(address))
            || is_own(address, own)
        {
            continue;
        }
        if one.is_some() {
            return None;
        }
        one = Some(address);
    }
    one.filter(|address| mail::is_address(address))
        .map(str::to_lowercase)
}

/// Whether a row may name everyone in its conversation, from how many `senders` it names,
/// its `messages` and the addresses it keeps as `written_to` (`Cast`). Not so for a row
/// kept before it knew its people, or with several messages before it knew everyone written
/// to, until it is listed again; nor with a full list of those.
pub fn names_everyone(senders: usize, messages: usize, written_to: usize) -> bool {
    senders > 0 && written_to < Cast::MOST_WRITTEN_TO && (messages <= 1 || written_to > 0)
}

/// Whom a conversation is with, in lower case, when that is one person or service
/// (`entry_among`). None when its sender is forged (`Authenticity::Fail`), and when its row
/// may not name everyone in it (`names_everyone`).
pub fn entry_of(row: &Row, own: &[String]) -> Option<String> {
    let (cast, header) = (&row.cast, &row.header);
    if row.authenticity == Authenticity::Fail
        || !names_everyone(cast.senders.len(), row.message_count, cast.written_to.len())
    {
        return None;
    }
    entry_among(
        std::iter::once(row.sender_address.as_str()).chain(cast.senders.iter().map(address_of)),
        cast.recipients
            .iter()
            .chain(&header.to)
            .chain(&header.cc)
            .map(address_of)
            .chain(cast.written_to.iter().map(String::as_str)),
        own,
    )
}

fn address_of(person: &mail::Person) -> &str {
    &person.address
}

/// Whether `address` is one nobody reads (`repo@noreply.github.com`): among a mail's
/// recipients it is no one else in the conversation.
fn unanswerable(address: &str) -> bool {
    address.rsplit_once('@').is_some_and(|(name, domain)| {
        let none = |part: &str| {
            part.eq_ignore_ascii_case("noreply") || part.eq_ignore_ascii_case("no-reply")
        };
        none(name) || domain.split('.').next().is_some_and(none)
    })
}

/// The groups among `entries` (whom with, and what): those of two or more, each in the order
/// given, the groups in the order of their first.
pub fn groups<T>(entries: impl IntoIterator<Item = (String, T)>) -> Vec<(String, Vec<T>)> {
    let mut groups: Vec<(String, Vec<T>)> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for (entry, one) in entries {
        let at = *at.entry(entry.clone()).or_insert_with(|| {
            groups.push((entry, Vec::new()));
            groups.len() - 1
        });
        groups[at].1.push(one);
    }
    groups.retain(|(_, of)| of.len() >= 2);
    groups
}

/// The conversations kept in a mailbox that can share a row, newest first, each with whom it
/// is with (`entry_of`): at most 20,000 are looked through. With `messages`, the messages
/// listed one by one. `records`: the account's record store, for an inbox to leave out its
/// blocked and waiting mail. Blocking (disk), never the network.
pub fn sender_rows(
    db: &MailStore,
    records: Option<&Store>,
    view: View,
    label_id: Option<&str>,
    own: &[String],
    messages: bool,
    options: GroupOptions,
) -> anyhow::Result<Vec<(String, Row)>> {
    let mut found = Vec::new();
    if !groups_senders(view) {
        return Ok(found);
    }
    let screen = records.map(Screen::load);
    let mut cursor: Option<String> = None;
    for _ in 0..LOOK_THROUGH / LOOK_PAGE {
        let mut page = db.page_of(
            view.base(),
            label_id,
            cursor.as_deref(),
            LOOK_PAGE,
            messages,
        )?;
        if let Some(screen) = &screen {
            screen.drop_rows(view, &mut page.rows);
        }
        found.extend(
            page.rows
                .into_iter()
                .filter(|row| options.takes(row.unread, row.starred))
                .filter_map(|row| Some((entry_of(&row, own)?, row))),
        );
        cursor = page.cursor;
        if page.at_edge || cursor.is_none() {
            break;
        }
    }
    Ok(found)
}

/// A sender whose conversations in one mailbox are looked for on the server.
#[derive(Clone, Copy, Debug)]
pub struct OfSender<'a> {
    /// The mailbox: one that groups (`groups_senders`).
    pub view: View,
    pub label_id: Option<&'a str>,
    pub label_name: Option<&'a str>,
    pub address: &'a str,
    /// The account's own addresses.
    pub own: &'a [String],
    pub unread_only: bool,
    /// Messages one by one (conversations off).
    pub messages: bool,
}

/// The search that finds a sender's conversations in a mailbox (`query`). It may find more:
/// `sender_page` keeps only theirs. None for an address that is not one, and a mailbox that
/// does not group.
pub fn sender_query(of: &OfSender) -> Option<String> {
    let address = of.address.trim().to_lowercase();
    if !mail::is_address(&address) || !groups_senders(of.view) {
        return None;
    }
    let is = |what| Term { not: false, what };
    let mut all = vec![is(What::With(address))];
    if of.view.base() == View::Done {
        // Not `in:done`, which on JMAP is the Archive folder alone.
        all.push(Term {
            not: true,
            what: What::In(Place::Inbox),
        });
    }
    all.extend(place(of).map(|place| is(What::In(place))));
    if of.unread_only {
        all.push(is(What::Is(Flag::Unread)));
    }
    let query = typed(all);
    let words = query.to_string();
    // An address may have characters a search reads as its own.
    (Query::parse(&words).ok()? == query).then_some(words)
}

/// The `in:` of a mailbox. None for All Mail and Done, which a search looks in anyway, and
/// for a label whose name a search would read as something else (`done`, `a"b`).
fn place(of: &OfSender) -> Option<Place> {
    Some(match of.view.base() {
        View::Trash => Place::Trash,
        View::Spam => Place::Spam,
        View::AllMail | View::Done => return None,
        View::Label(_) => {
            let name = of.label_name?;
            let place = Place::Named(name.to_string());
            let query = typed(vec![Term {
                not: false,
                what: What::In(place.clone()),
            }]);
            let read = Query::parse(&query.to_string()).ok()?;
            // Gmail takes a name without quotes, where a bracket would be one of its own.
            if read != query || name.contains(['(', ')', '{', '}']) {
                return None;
            }
            place
        }
        _ => Place::Inbox,
    })
}

/// A search all of whose words must match.
fn typed(all: Vec<Term>) -> Query {
    Query {
        groups: all.into_iter().map(|term| Group(vec![term])).collect(),
    }
}

/// The next conversations with a sender in a mailbox, newest first, and where the page after
/// them starts. The server's search finds them (`sender_query`), and each is looked at again
/// here: it is with that address alone (`entry_of`) and in the mailbox. No search reaches a
/// shared mailbox's folder: that is looked through as it is listed. A page where none is
/// left goes on to the next one, up to 5 in a row: an empty list with a page after it is
/// then for the caller to go on with. Nothing is kept. Blocking (network).
pub fn sender_page(
    client: &mail::Client,
    store: &Store,
    of: &OfSender,
    page: Option<&str>,
) -> anyhow::Result<(Vec<Summary>, Option<String>)> {
    let Some(query) = sender_query(of) else {
        return Ok((Vec::new(), None));
    };
    let (view, address) = (of.view.base(), of.address.trim().to_lowercase());
    let shared = of
        .label_id
        .is_some_and(|id| crate::scoping::split(id).is_some());
    let (looked_in, what) = if shared {
        (of.view, of.label_id)
    } else {
        (View::Search, Some(query.as_str()))
    };
    let mut page = page.map(str::to_string);
    for _ in 0..EMPTY_PAGES {
        let from = page.as_deref();
        let (mut found, next) = if of.messages {
            client.messages_page(looked_in, what, PAGE, from)?
        } else {
            client.threads_page(looked_in, what, PAGE, from)?
        };
        found.retain(|thread| {
            (thread.unread || !of.unread_only)
                && belongs(client, view, of.label_id, thread)
                && entry_of(&Row::from_summary(thread.clone()), of.own).as_ref() == Some(&address)
        });
        if inbox_like(view) {
            crate::screener::judge(client, store, &found);
        }
        Screen::load(store).drop_threads(view, &mut found);
        page = next;
        if !found.is_empty() || page.is_none() {
            return Ok((found, page));
        }
    }
    Ok((Vec::new(), page))
}

/// Whether a thread a search found is in the mailbox `view`. Not in Done while any of it is
/// in the inbox, Trash or Spam: what is done to the row would reach that too.
fn belongs(client: &mail::Client, view: View, label_id: Option<&str>, thread: &Summary) -> bool {
    let elsewhere = |label: &String| ["INBOX", "TRASH", "SPAM"].contains(&label.as_str());
    view.takes_on(thread, label_id, client.done_label().as_deref())
        && !(view == View::Done && thread.labels.iter().any(elsewhere))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Fake;
    use std::sync::Arc;

    const ME: &str = "me@example.com";
    const ALIAS: &str = "hello@work.example";
    const ANA: &str = "ana@x.com";
    const BEN: &str = "ben@x.com";

    fn own() -> Vec<String> {
        vec![ME.into(), ALIAS.into()]
    }

    fn person(address: &str) -> mail::Person {
        mail::Person {
            name: String::new(),
            address: address.into(),
        }
    }

    /// A message from `from`, written to `to` and copied to `cc`.
    fn met(from: &str, to: &[&str], cc: &[&str]) -> mail::Met {
        let people = |all: &[&str]| all.iter().map(|a| person(a)).collect();
        mail::Met {
            from: person(from),
            to: people(to),
            cc: people(cc),
            timestamp_ms: 0,
            sent: from == ME,
        }
    }

    /// Makes `summary` a message from `from`, with its people as a provider lists them.
    fn sent_by(summary: &mut Summary, from: &str) {
        summary.sender_address = from.into();
        summary.senders = vec![from.into()];
        summary.people = vec![met(from, &[], &[])];
    }

    /// The row of a conversation of `messages`, oldest first.
    fn row(messages: Vec<mail::Met>) -> Row {
        let mut summary = Fake::thread("t", &["INBOX"], 1);
        summary.sender_address = messages.last().unwrap().from.address.clone();
        summary.people = messages;
        Row::from_summary(summary)
    }

    fn entry(messages: Vec<mail::Met>) -> Option<String> {
        entry_of(&row(messages), &own())
    }

    #[test]
    fn a_third_person_copied_on_an_old_message_keeps_the_row_apart() {
        let old = met(ANA, &[ME], &[BEN]);
        let new = met(ANA, &[ME], &[]);
        assert_eq!(entry(vec![old, new.clone()]), None);
        assert_eq!(entry(vec![new.clone(), new]).as_deref(), Some(ANA));
        // The latest message's own copies, once it is read.
        let mut read = row(vec![met(ANA, &[ME], &[])]);
        read.header.cc = vec![person(BEN)];
        assert_eq!(entry_of(&read, &own()), None);
    }

    #[test]
    fn my_address_with_a_tag_is_mine() {
        let mine = |address: &str, own: &str| is_own(address, &[own.to_string()]);
        for address in [
            "me+shop@gmail.com",
            "m.e@gmail.com",
            "ME@googlemail.com",
            "M.e+a.b@GoogleMail.com",
        ] {
            assert!(mine(address, "me@gmail.com"), "{address}");
        }
        assert!(mine("me@gmail.com", "m.e@gmail.com"));
        assert!(mine("me+a@x.com", "me@x.com"));
        assert!(mine("me+a@x.com", "me+a@x.com"));
        assert!(!mine("m.e@x.com", "me@x.com"));
        assert!(!mine("me@x.com", "me+a@x.com"));
        assert!(!mine("me@gmail.com", "me@x.com"));
        assert!(!mine("some@gmail.com", "me@gmail.com"));
    }

    #[test]
    fn an_alias_is_mine() {
        let found = entry(vec![met(ANA, &["Hello@Work.example"], &[ME])]);
        assert_eq!(found.as_deref(), Some(ANA));
    }

    #[test]
    fn noreply_among_the_recipients_is_no_one() {
        for nobody in [
            "noreply@github.com",
            "No-Reply@shop.example",
            "repo@noreply.github.com",
        ] {
            let found = entry(vec![met(ANA, &[ME, nobody], &[])]);
            assert_eq!(found.as_deref(), Some(ANA), "{nobody}");
        }
        // As the sender it is the service itself.
        let found = entry(vec![met("noreply@github.com", &[ME], &[])]);
        assert_eq!(found.as_deref(), Some("noreply@github.com"));
    }

    #[test]
    fn mail_to_myself_shares_no_row() {
        assert_eq!(entry(vec![met(ME, &[ME], &[])]), None);
        assert_eq!(entry(vec![met(ME, &[ALIAS], &[])]), None);
    }

    #[test]
    fn case_does_not_matter() {
        let found = entry(vec![
            met("Ana@X.com", &["Me@Example.com"], &[]),
            met(ME, &["ANA@x.com"], &[]),
        ]);
        assert_eq!(found.as_deref(), Some(ANA));
    }

    #[test]
    fn a_forged_sender_shares_no_row() {
        let mut row = row(vec![met(ANA, &[ME], &[])]);
        for (authenticity, shares) in [
            (Authenticity::Fail, false),
            (Authenticity::Unknown, true),
            (Authenticity::Pass, true),
        ] {
            row.authenticity = authenticity;
            assert_eq!(entry_of(&row, &own()).is_some(), shares);
        }
    }

    #[test]
    fn ten_recipients_kept_and_a_full_list_shares_no_row() {
        let tagged: Vec<String> = (0..12).map(|n| format!("me+{n}@example.com")).collect();
        let tagged: Vec<&str> = tagged.iter().map(String::as_str).collect();
        // An older message, so that the latest one's recipients do not tell.
        let long = row(vec![met(ANA, &tagged, &[]), met(ANA, &[ME], &[])]);
        assert_eq!(long.cast.written_to.len(), 10);
        assert_eq!(entry_of(&long, &own()), None);
        let nine = row(vec![met(ANA, &tagged[..8], &[]), met(ANA, &[ME], &[])]);
        assert_eq!(nine.cast.written_to.len(), 9);
        assert_eq!(entry_of(&nine, &own()).as_deref(), Some(ANA));
    }

    #[test]
    fn a_row_kept_before_reads_without_the_new_field() {
        let kept = r#"{"senders":[{"name":"Ana","address":"ana@x.com"}],
            "recipients":[{"name":"","address":"me@example.com"}]}"#;
        let mut row = Row {
            cast: serde_json::from_str(kept).unwrap(),
            ..Row::default()
        };
        assert!(row.cast.written_to.is_empty());
        assert_eq!(entry_of(&row, &own()).as_deref(), Some(ANA));
        // With several messages, someone on an older one may be missing until it is listed
        // again.
        row.message_count = 2;
        assert_eq!(entry_of(&row, &own()), None);
        row.cast.written_to = vec![ME.into()];
        assert_eq!(entry_of(&row, &own()).as_deref(), Some(ANA));
        row.cast.recipients.push(person(BEN));
        assert_eq!(entry_of(&row, &own()), None);
    }

    #[test]
    fn a_row_kept_without_its_people_shares_no_row() {
        let mut row = row(vec![met(ANA, &[ME], &[])]);
        row.cast = Cast::default();
        assert_eq!(entry_of(&row, &own()), None);
        row.header.to = vec![person(ME)];
        assert_eq!(entry_of(&row, &own()), None);
    }

    #[test]
    fn blind_copies_and_my_own_messages() {
        // Sent to me in Bcc: written to no one.
        assert_eq!(entry(vec![met(ANA, &[], &[])]).as_deref(), Some(ANA));
        let mine = met(ME, &[ANA], &[]);
        assert_eq!(entry(vec![mine.clone(), mine]).as_deref(), Some(ANA));
    }

    #[test]
    fn which_mailboxes_group() {
        for view in [
            View::Inbox,
            View::Primary,
            View::Updates,
            View::Promotions,
            View::Social,
            View::Priority,
            View::Other,
            View::Label(0),
            View::AllMail,
            View::Done,
            View::Trash,
            View::Spam,
        ] {
            assert!(groups_senders(view), "{view:?}");
            assert!(groups_senders(View::every(view)), "every {view:?}");
        }
        for view in [
            View::Search,
            View::Sent,
            View::Drafts,
            View::Snoozed,
            View::Reminders,
            View::Starred,
            View::Scheduled,
        ] {
            assert!(!groups_senders(view), "{view:?}");
            assert!(!groups_senders(View::every(view)), "every {view:?}");
        }
    }

    #[test]
    fn a_group_is_two_or_more_in_list_order() {
        let entries = [("b", 1), ("a", 2), ("c", 3), ("a", 4), ("b", 5)];
        let found = groups(entries.map(|(entry, n)| (entry.to_string(), n)));
        assert_eq!(
            found,
            [("b".to_string(), vec![1, 5]), ("a".to_string(), vec![2, 4])]
        );
    }

    /// `count` conversations of `view`, each with `labels` and the third ones Ben's, the
    /// rest Ana's, listed into a store of their own.
    fn kept(view: View, labels: &[&str], count: i64) -> Arc<MailStore> {
        let fake = Fake::new(ME);
        for n in 0..count {
            let mut labels = labels.to_vec();
            if n % 2 == 1 {
                labels.push("UNREAD");
            }
            if n % 5 == 0 {
                labels.push("STARRED");
            }
            let mut summary = Fake::thread(&format!("t{n}"), &labels, 1_000_000 - n);
            let from = if n % 3 == 2 { BEN } else { ANA };
            sent_by(&mut summary, from);
            fake.add(summary);
        }
        let db = MailStore::temp();
        db.set_window(crate::mailstore::Window::Everything).unwrap();
        let client: Arc<mail::Client> = fake;
        let mut cursor = None;
        loop {
            let page =
                crate::mailstore::page(&*client, &db, view, None, cursor.as_deref(), 500).unwrap();
            cursor = page.cursor;
            if cursor.is_none() {
                return db;
            }
        }
    }

    fn found(
        db: &MailStore,
        records: Option<&Store>,
        view: View,
        options: GroupOptions,
    ) -> Vec<(String, String)> {
        let rows = sender_rows(db, records, view, None, &own(), false, options).unwrap();
        rows.into_iter()
            .map(|(entry, row)| (entry, row.id.unwrap()))
            .collect()
    }

    #[test]
    fn kept_mail_is_read_page_after_page() {
        let records = Store::temp();
        crate::blocking::set(&records, BEN, true).unwrap();
        let all = GroupOptions::default();
        let inbox = kept(View::Inbox, &["INBOX"], 1_200);
        let rows = found(&inbox, None, View::Inbox, all);
        assert_eq!(rows.len(), 1_200);
        assert_eq!(rows[0], (ANA.to_string(), "t0".to_string()));
        assert_eq!(rows[1_199], (BEN.to_string(), "t1199".to_string()));
        // A blocked sender is in no inbox, but is in Trash.
        let rows = found(&inbox, Some(&records), View::Inbox, all);
        assert_eq!(rows.len(), 800);
        assert!(rows.iter().all(|(entry, _)| entry == ANA));
        let trash = kept(View::Trash, &["TRASH"], 6);
        let rows = found(&trash, Some(&records), View::Trash, all);
        assert_eq!(rows.len(), 6);
    }

    #[test]
    fn the_options_leave_conversations_out() {
        let db = kept(View::Inbox, &["INBOX"], 6);
        let ids = |options| -> Vec<String> {
            let rows = found(&db, None, View::Inbox, options);
            rows.into_iter().map(|(_, id)| id).collect()
        };
        let unread = GroupOptions {
            unread_only: true,
            ..Default::default()
        };
        assert_eq!(ids(unread), ["t1", "t3", "t5"]);
        let apart = GroupOptions {
            starred_apart: true,
            ..Default::default()
        };
        assert_eq!(ids(apart), ["t1", "t2", "t3", "t4"]);
        // A mailbox that does not group has none.
        assert!(found(&db, None, View::Sent, unread).is_empty());
    }

    fn of_ana(view: View, own: &[String]) -> OfSender<'_> {
        OfSender {
            view,
            label_id: None,
            label_name: None,
            address: ANA,
            own,
            unread_only: false,
            messages: false,
        }
    }

    /// Adds a conversation from `from` that the search for `of` finds: the fake finds one
    /// by its subject.
    fn findable(fake: &Fake, of: &OfSender, id: &str, from: &str, labels: &[&str], at: i64) {
        let mut summary = Fake::thread(id, labels, at);
        sent_by(&mut summary, from);
        summary.subject = sender_query(of).unwrap();
        fake.add(summary);
    }

    fn ids((rows, _): (Vec<Summary>, Option<String>)) -> Vec<String> {
        rows.into_iter().map(|row| row.id).collect()
    }

    #[test]
    fn the_words_for_each_mailbox() {
        let own = own();
        let words = |view| sender_query(&of_ana(view, &own));
        for view in [View::Inbox, View::Primary, View::Promotions, View::Other] {
            assert_eq!(words(view).as_deref(), Some("with:ana@x.com in:inbox"));
            let every = words(View::every(view));
            assert_eq!(every.as_deref(), Some("with:ana@x.com in:inbox"));
        }
        for (view, expected) in [
            (View::Trash, "with:ana@x.com in:trash"),
            (View::Spam, "with:ana@x.com in:spam"),
            (View::Done, "with:ana@x.com -in:inbox"),
            (View::AllMail, "with:ana@x.com"),
        ] {
            assert_eq!(words(view).as_deref(), Some(expected));
        }
        assert_eq!(words(View::Sent), None);
        let label = OfSender {
            label_id: Some("L1"),
            label_name: Some("Work/My team"),
            ..of_ana(View::Label(0), &own)
        };
        let expected = "with:ana@x.com in:\"Work/My team\"";
        assert_eq!(sender_query(&label).as_deref(), Some(expected));
        let unread = OfSender {
            unread_only: true,
            address: " Ana@X.com ",
            ..of_ana(View::Inbox, &own)
        };
        let expected = "with:ana@x.com in:inbox is:unread";
        assert_eq!(sender_query(&unread).as_deref(), Some(expected));
        for address in ["", "ana", "ana@x.com in:trash", "{ana@x.com"] {
            let of = OfSender {
                address,
                ..of_ana(View::Inbox, &own)
            };
            assert_eq!(sender_query(&of), None, "{address}");
        }
    }

    #[test]
    fn a_label_named_like_a_search_word_is_searched_without_it() {
        let own = own();
        for name in ["done", "Inbox", "starred", "a\"b", "a (b)", "{a"] {
            let of = OfSender {
                label_id: Some("L1"),
                label_name: Some(name),
                ..of_ana(View::Label(0), &own)
            };
            assert_eq!(sender_query(&of).as_deref(), Some("with:ana@x.com"));
            let fake = Fake::new(ME);
            findable(&fake, &of, "in", ANA, &["L1", "INBOX"], 2);
            findable(&fake, &of, "out", ANA, &["INBOX"], 1);
            let page = sender_page(&*fake, &Store::temp(), &of, None).unwrap();
            assert_eq!(ids(page), ["in"], "{name}");
        }
    }

    #[test]
    fn part_of_an_address_is_not_the_sender() {
        let own = own();
        let of = of_ana(View::Inbox, &own);
        let fake = Fake::new(ME);
        findable(&fake, &of, "ana", "Ana@X.com", &["INBOX"], 2);
        findable(&fake, &of, "diana", "diana@x.com", &["INBOX"], 1);
        let page = sender_page(&*fake, &Store::temp(), &of, None).unwrap();
        assert_eq!(ids(page), ["ana"]);
    }

    #[test]
    fn a_tab_keeps_only_its_own() {
        let own = own();
        let of = of_ana(View::Primary, &own);
        let fake = Fake::new(ME);
        findable(&fake, &of, "own", ANA, &["INBOX", "CATEGORY_PERSONAL"], 2);
        findable(
            &fake,
            &of,
            "other",
            ANA,
            &["INBOX", "CATEGORY_PROMOTIONS"],
            1,
        );
        let page = sender_page(&*fake, &Store::temp(), &of, None).unwrap();
        assert_eq!(ids(page), ["own"]);
    }

    #[test]
    fn done_leaves_out_inbox_trash_and_spam() {
        let own = own();
        let of = of_ana(View::Done, &own);
        let fake = Fake::new(ME);
        findable(&fake, &of, "done", ANA, &["L1"], 9);
        for (at, label) in ["INBOX", "TRASH", "SPAM", mail::SHARED].iter().enumerate() {
            findable(&fake, &of, label, ANA, &[label], at as i64);
        }
        // An older message is done, the newest one is in the inbox.
        findable(&fake, &of, "both", ANA, &["INBOX"], 8);
        let mut threads = fake.threads.lock().unwrap();
        let both = threads.iter_mut().find(|t| t.id == "both").unwrap();
        both.message_labels.insert(0, Vec::new());
        drop(threads);
        let page = sender_page(&*fake, &Store::temp(), &of, None).unwrap();
        assert_eq!(ids(page), ["done"]);
    }

    #[test]
    fn done_is_its_label_alone_where_one_is_chosen() {
        let own = own();
        let of = of_ana(View::Done, &own);
        let fake = Fake::new(ME);
        *fake.done_label.lock().unwrap() = Some("L1".to_string());
        findable(&fake, &of, "done", ANA, &["L1"], 2);
        findable(&fake, &of, "filed", ANA, &["L2"], 1);
        let page = sender_page(&*fake, &Store::temp(), &of, None).unwrap();
        assert_eq!(ids(page), ["done"]);
    }

    #[test]
    fn a_shared_mailboxes_folder_is_looked_through() {
        let own = own();
        let of = OfSender {
            label_id: Some("b;L1"),
            label_name: Some("Work"),
            unread_only: true,
            ..of_ana(View::Label(0), &own)
        };
        let fake = Fake::new(ME);
        // No search finds these: it looks in the account's own mail.
        for (id, from, labels) in [
            ("ana", ANA, vec!["b;L1", mail::SHARED, "UNREAD"]),
            ("ben", BEN, vec!["b;L1", mail::SHARED, "UNREAD"]),
            ("read", ANA, vec!["b;L1", mail::SHARED]),
            ("elsewhere", ANA, vec!["b;L2", mail::SHARED, "UNREAD"]),
        ] {
            let mut summary = Fake::thread(id, &labels, 1);
            sent_by(&mut summary, from);
            fake.add(summary);
        }
        let page = sender_page(&*fake, &Store::temp(), &of, None).unwrap();
        assert_eq!(ids(page), ["ana"]);
    }

    #[test]
    fn only_the_unread_when_asked() {
        let own = own();
        let of = OfSender {
            unread_only: true,
            ..of_ana(View::Inbox, &own)
        };
        let fake = Fake::new(ME);
        findable(&fake, &of, "new", ANA, &["INBOX", "UNREAD"], 2);
        findable(&fake, &of, "read", ANA, &["INBOX"], 1);
        let page = sender_page(&*fake, &Store::temp(), &of, None).unwrap();
        assert_eq!(ids(page), ["new"]);
    }

    #[test]
    fn empty_pages_go_on_five_times_then_wait() {
        let own = own();
        let of = of_ana(View::Inbox, &own);
        let asked = |fake: &Fake| fake.requests.load(std::sync::atomic::Ordering::SeqCst);
        let others = |fake: &Fake| {
            for n in 0..200 {
                let id = format!("d{n}");
                findable(fake, &of, &id, "diana@x.com", &["INBOX"], 1_000 - n);
            }
        };
        let fake = Fake::new(ME);
        others(&fake);
        let store = Store::temp();
        let (rows, page) = sender_page(&*fake, &store, &of, None).unwrap();
        assert!(rows.is_empty());
        assert_eq!((page.as_deref(), asked(&fake)), (Some("150"), 5));
        // The rest, to the end: nothing, and no page after it.
        let (rows, page) = sender_page(&*fake, &store, &of, page.as_deref()).unwrap();
        assert!(rows.is_empty());
        assert_eq!((page, asked(&fake)), (None, 7));

        let fake = Fake::new(ME);
        others(&fake);
        // Among the third thirty.
        findable(&fake, &of, "ana", ANA, &["INBOX"], 930);
        let (rows, page) = sender_page(&*fake, &store, &of, None).unwrap();
        assert_eq!((rows.len(), asked(&fake)), (1, 3));
        assert_eq!(page.as_deref(), Some("90"));
    }

    #[test]
    fn blocked_and_waiting_senders_stay_out_of_an_inbox() {
        let own = own();
        let blocked = Store::temp();
        crate::blocking::set(&blocked, ANA, true).unwrap();
        let waiting = Store::temp();
        crate::screener::set_on(&waiting, true, 0).unwrap();
        for (view, label, shown) in [(View::Inbox, "INBOX", 0), (View::Trash, "TRASH", 1)] {
            let of = of_ana(view, &own);
            let fake = Fake::new(ME);
            findable(&fake, &of, "ana", ANA, &[label], 10);
            for store in [&blocked, &waiting] {
                let page = sender_page(&*fake, store, &of, None).unwrap();
                assert_eq!(page.0.len(), shown, "{view:?}");
            }
            let page = sender_page(&*fake, &Store::temp(), &of, None).unwrap();
            assert_eq!(ids(page), ["ana"]);
        }
    }

    #[test]
    fn messages_are_paged_with_conversations_off() {
        let own = own();
        let of = OfSender {
            messages: true,
            ..of_ana(View::Inbox, &own)
        };
        let fake = Fake::new(ME);
        fake.add_message("t", "m1", &["INBOX"], 1);
        fake.add_message("t", "m2", &["INBOX"], 2);
        for message in fake.messages.lock().unwrap().iter_mut() {
            message.subject = sender_query(&of).unwrap();
            sent_by(message, ANA);
        }
        let page = sender_page(&*fake, &Store::temp(), &of, None).unwrap();
        let expected = ["m2", "m1"].map(|m| mail::message_row_id("t", m));
        assert_eq!(ids(page), expected);
    }

    #[test]
    fn an_address_that_is_none_asks_nothing() {
        let own = own();
        let of = OfSender {
            address: "ana",
            ..of_ana(View::Inbox, &own)
        };
        let fake = Fake::new(ME);
        let page = sender_page(&*fake, &Store::temp(), &of, None).unwrap();
        assert!(page.0.is_empty() && page.1.is_none());
        assert_eq!(fake.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
    }
}
