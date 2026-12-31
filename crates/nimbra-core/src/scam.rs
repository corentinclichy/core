//! Scam and look-alike warnings, worked out on the device with no list of brands: a message
//! is weighed against the senders the user already gets genuine mail from (`Senders`) and
//! against itself (who its name and links say it is, against where it came from).
//!
//! What decides each rule: would an honest sender ever do this? Honest mail disagrees with
//! itself every day. A shop's receipt comes from a till company, links go through click
//! tracking, people have a second mailbox, a company has a second domain. So a
//! disagreement alone (`WEAK`) never warns: it is only told beside something that does.
//! What warns is a disguise, which only makes sense to someone hiding who they are: letters
//! swapped for look-alikes, a known company's name joined to "verify" or "login", a program
//! dressed as a document, mail its own domain says to refuse. That is `Level::Strong`; what
//! an honest sender does only rarely is `Level::Quiet`. Mail that failed the checks on where
//! it came from has lost the benefit of the doubt, so there a disagreement is quiet too.
//!
//! Nothing here ever says a message is safe.

mod page;
mod stranger;

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::avatars::is_personal;
use crate::listing::Header;
use crate::mail::{Attachment, Authenticity, Message, Person, Proof, organisation};
use crate::rich::{Block, Kind};

const DAY_MS: i64 = 86_400_000;
/// Different days a domain's genuine mail must arrive on, and how far apart the first and
/// last of them, before it is familiar: a scammer can't earn it with a few quick messages.
const FAMILIAR_DAYS: usize = 3;
const FAMILIAR_SPAN_DAYS: i64 = 14;
/// Recent days kept per domain, so a day is counted once.
const DAYS_KEPT: usize = 8;
const MOST_DOMAINS: usize = 4000;
/// Past `MOST_DOMAINS`, pruned down to this many, so a full history isn't sorted per message.
const PRUNED_TO: usize = 3600;
/// The most sites one message's links are compared by, and the most signs told: a crafted
/// one can hold tens of thousands.
const MOST_SITES: usize = 1000;
const MOST_SIGNS: usize = 40;
/// Names shorter than this that differ only in `i` and `l` are words of their own
/// (`mail`, `mall`).
const SHORTEST_SWAP: usize = 6;
/// The shortest company name (a domain's label) compared: shorter ones match by chance.
const SHORTEST_NAME: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// One line under the sender, initials in place of a logo.
    Quiet,
    /// A banner, and a shield in place of the sender's picture.
    Strong,
}

/// A reason, as the app words it. Domains are organisational domains (`mail::organisation`).
/// How much each one weighs is `check`'s to say, as it depends on the rest of the message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "sign", rename_all = "snake_case")]
pub enum Sign {
    /// One or two letters off a domain the user knows, or the same name written with
    /// letters that only look alike (`paypa1.com`, Cyrillic `о`).
    LookAlike { domain: String, like: String },
    /// A known company's name inside a new domain (`verify-shopify.com`).
    NameInDomain { domain: String, like: String },
    /// A known domain's name under another ending (`shopify.co`): most often the same
    /// company in another country.
    OtherEnding { domain: String, like: String },
    /// The sender's name is a company the user knows, and the mail came from a new domain of
    /// another company: how every booking, receipt and newsletter service writes.
    ClaimsCompany {
        name: String,
        domain: String,
        site: String,
    },
    /// A company's name sent from a personal mailbox (Gmail, iCloud and the like).
    PersonalMailbox {
        name: String,
        address: String,
        site: String,
    },
    /// A link whose text is one web address and which opens another site: how click tracking
    /// works.
    LinkMismatch { shown: String, opens: String },
    /// A link whose text is one web address and which opens a look-alike of it
    /// (`wwwexample.com` for `example.com`, `paypa1.com`).
    LinkLookAlike { shown: String, opens: String },
    /// A link, whatever its text, to a site made to pass for a company the user knows or the
    /// sender's name claims (`Named::disguised`).
    OpensLookAlike { like: String, opens: String },
    /// A link that opens a bare number address on the internet, and doesn't show it.
    NumberLink { opens: String },
    /// The user's provider says DMARC failed for the From domain.
    FailedChecks { domain: String },
    /// The sender's name is someone the user writes to, from a personal mailbox that isn't
    /// one of theirs and says nothing of them.
    KnownName {
        name: String,
        address: String,
        usual: String,
    },
    /// The sender's name is a company, but the address is empty or can't be read.
    UnreadableSender { name: String, site: String },
    /// The message names a company, and its links open a page on a service where anyone can
    /// make one (`web.app`, `github.io`: the Public Suffix List's private part).
    HostedPage { site: String, opens: String },
    /// An email address in the sender's name that isn't theirs.
    AddressInName { name: String },
    /// A file made to look like another kind (`invoice.pdf.exe`), or a program or web page
    /// sent by a new sender.
    RiskyFile { name: String },
    /// Replies go to a domain other than the sender's, to an address never written to.
    RepliesElsewhere { address: String },
    /// The first genuine mail from this domain.
    FirstFromDomain { domain: String },
    /// The message never shows who sent it: its links leave the sender's site, and neither
    /// that site nor the one they open is named in it (`stranger`).
    Nameless { domain: String, opens: String },
    /// Thousands of letters in the message that no reader sees.
    HiddenText,
    /// A From address no mail can come from.
    ImpossibleAddress { address: String },
    /// Invisible or look-alike letters inside the sender's name or the subject.
    OddLetters { text: String },
    /// The sender goes by the user's own address or company, from somewhere else.
    YourName { name: String },
    /// Word of the user's mailbox from someone other than who runs it.
    MailboxNotice,
    /// Greets the user by their email address.
    GreetsByAddress,
    /// Nothing but a picture, from a sender that isn't proven.
    OnlyPicture,
}

/// What a sign weighs in a message: enough to warn on its own, or `WEAK`.
type Weight = Option<Level>;
const STRONG: Weight = Some(Level::Strong);
const QUIET: Weight = Some(Level::Quiet);
/// What honest senders do every day: told beside a sign that warns, never a warning.
const WEAK: Weight = None;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub level: Level,
    /// The strongest first.
    pub signs: Vec<Sign>,
}

/// What a sender is trusted or reported by: their domain, or their address at a personal
/// mail provider.
fn entry_of(address: &str) -> String {
    match org_of(address) {
        Some(org) if !is_personal(&org) => org,
        _ => address.trim().to_lowercase(),
    }
}

/// What the user's own mail says of a domain.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Seen {
    /// The latest days (since the epoch) genuine mail came from it, newest first: enough to
    /// count each day once.
    #[serde(default)]
    days: Vec<i64>,
    /// The earliest such day, and on how many days in all.
    #[serde(default)]
    first: Option<i64>,
    #[serde(default)]
    count: usize,
    /// The user wrote to someone there.
    #[serde(default)]
    wrote: bool,
}

impl Seen {
    /// Familiar: genuine mail on `FAMILIAR_DAYS` days at least `FAMILIAR_SPAN_DAYS` apart
    /// (a daily sender gets there in two weeks), or written to.
    fn known(&self) -> bool {
        let (Some(&last), Some(&oldest)) = (self.days.first(), self.days.last()) else {
            return self.wrote;
        };
        let first = self.first.unwrap_or(oldest).min(oldest);
        let count = self.count.max(self.days.len());
        self.wrote || (count >= FAMILIAR_DAYS && last - first >= FAMILIAR_SPAN_DAYS)
    }

    fn last(&self) -> i64 {
        self.days.first().copied().unwrap_or(0)
    }

    /// Counts genuine mail on `day`. Whether that changed anything.
    fn note(&mut self, day: i64) -> bool {
        if self.days.contains(&day) {
            return false;
        }
        // Past the days kept, a day is counted only when older than any counted yet (the
        // history fill reads newest first); one between may have been counted before.
        let place = self.days.partition_point(|d| *d > day);
        if place >= DAYS_KEPT {
            if self.first.is_some_and(|first| day < first) {
                self.first = Some(day);
                self.count += 1;
                return true;
            }
            return false;
        }
        self.count = self.count.max(self.days.len()) + 1;
        self.first = Some(self.first.map_or(day, |first| first.min(day)));
        self.days.insert(place, day);
        self.days.truncate(DAYS_KEPT);
        true
    }
}

/// The domains the user gets genuine mail from (DMARC passed for them) or writes to, and the
/// senders they chose to trust. Kept with the account's contacts, on the device only, so
/// deleting mail doesn't forget them.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Senders {
    #[serde(default)]
    domains: HashMap<String, Seen>,
    /// Domains, or addresses at a personal mail provider, trusted by the user.
    #[serde(default)]
    trusted: Vec<String>,
    /// Domains the user reported as phishing: never familiar again, never trusted.
    #[serde(default)]
    reported: Vec<String>,
    /// Addresses at personal mail providers the user wrote to (`wrote`).
    #[serde(default)]
    wrote_personal: HashSet<String>,
    /// Addresses at personal mail providers genuine mail came from (`heard`): there the
    /// address, not the domain, is who writes.
    #[serde(default)]
    mailboxes: HashMap<String, Seen>,
    /// The mail kept before senders were has been learnt from (`learn_kept`).
    #[serde(default)]
    learnt_kept: bool,
    /// The user's own organisational domains (not personal providers).
    #[serde(default, skip)]
    own: Vec<String>,
    /// The user's own addresses, in lowercase.
    #[serde(default, skip)]
    addresses: Vec<String>,
    /// The personal mail providers the user's own addresses are at (`gmail.com`): compared
    /// against as a known company is, never a known sender.
    #[serde(default, skip)]
    provider: Vec<String>,
    /// The people the user wrote to: each one's name, as `name_key` gives it, and address.
    #[serde(default, skip)]
    people: Vec<(String, String)>,
    /// Every address the user wrote to.
    #[serde(default, skip)]
    wrote_to: HashSet<String>,
    /// `companies`, once asked for: thousands, which every row of a list is checked against.
    /// Emptied (`changed`) when the domains they come from change.
    #[serde(skip)]
    companies: OnceLock<Vec<Company>>,
}

/// Whether they know the same, so that a check says the same with either.
impl PartialEq for Senders {
    fn eq(&self, other: &Self) -> bool {
        self.domains == other.domains
            && self.trusted == other.trusted
            && self.reported == other.reported
            && self.wrote_personal == other.wrote_personal
            && self.mailboxes == other.mailboxes
            && self.own == other.own
            && self.addresses == other.addresses
            && self.provider == other.provider
            && self.people == other.people
            && self.wrote_to == other.wrote_to
    }
}

impl Senders {
    /// Notes genuine mail from `address` (DMARC passed for its domain) at `at_ms`.
    pub fn heard(&mut self, address: &str, at_ms: i64) -> bool {
        let Some(org) = org_of(address) else {
            return false;
        };
        self.changed();
        let day = at_ms.div_euclid(DAY_MS);
        if is_personal(&org) {
            // At a personal provider the address is the sender, not the domain.
            let address = address.trim().to_lowercase();
            if self.reported.contains(&address) {
                return false;
            }
            let fresh = !self.mailboxes.contains_key(&address);
            let changed = self.mailboxes.entry(address).or_default().note(day);
            if fresh {
                prune(&mut self.mailboxes);
            }
            return changed;
        }
        if self.reported.contains(&org) {
            return false;
        }
        let fresh = !self.domains.contains_key(&org);
        let changed = self.domains.entry(org).or_default().note(day);
        if fresh {
            prune(&mut self.domains);
        }
        changed
    }

    /// Notes that the user wrote to `address`.
    pub fn wrote(&mut self, address: &str) -> bool {
        let Some(org) = org_of(address) else {
            return false;
        };
        if is_personal(&org) {
            return self.wrote_personal.len() < MOST_DOMAINS
                && self.wrote_personal.insert(address.trim().to_lowercase());
        }
        self.changed();
        let seen = self.domains.entry(org).or_default();
        let changed = !seen.wrote;
        seen.wrote = true;
        changed
    }

    /// Learns from the mail kept on the device before senders were (`kept`). Mail kept from
    /// then on is learnt from as it comes.
    pub fn learn_kept(&mut self, kept: &Kept) {
        for (address, at) in &kept.heard {
            self.heard(address, *at);
        }
        for address in &kept.wrote {
            self.wrote(address);
        }
        self.learnt_kept = true;
    }

    /// Whether `learn_kept` was done: going through the mail kept again would teach nothing.
    pub fn learnt_kept(&self) -> bool {
        self.learnt_kept
    }

    /// Trusts `address`'s domain, or the address itself at a personal mail provider.
    pub fn trust(&mut self, address: &str) {
        let entry = entry_of(address);
        // No address: trusting it would trust everyone who hides theirs.
        if entry.is_empty() {
            return;
        }
        self.unreport(address);
        if !self.trusted.contains(&entry) {
            self.trusted.push(entry);
        }
    }

    /// Reported as phishing: `address`'s domain (the address itself at a personal mail
    /// provider) is not familiar, however much came from it or the user wrote to it, and the
    /// sender is no longer trusted.
    pub fn report(&mut self, address: &str) {
        let entry = entry_of(address);
        if entry.is_empty() {
            return;
        }
        let address = address.trim().to_lowercase();
        self.trusted.retain(|t| *t != address && *t != entry);
        if !self.reported.contains(&entry) {
            self.changed();
            self.reported.push(entry);
        }
    }

    /// `report` taken back: its message was moved out of Spam. Whether it had been reported.
    pub fn unreport(&mut self, address: &str) -> bool {
        let entry = entry_of(address);
        let before = self.reported.len();
        self.changed();
        self.reported.retain(|r| *r != entry);
        self.reported.len() < before
    }

    /// Adds what `other` learnt, and the choices made there, which are the later ones.
    pub(crate) fn merge(&mut self, other: &Senders) {
        self.changed();
        for (mine, theirs) in [
            (&mut self.domains, &other.domains),
            (&mut self.mailboxes, &other.mailboxes),
        ] {
            for (sender, seen) in theirs {
                let known = mine.entry(sender.clone()).or_default();
                known.wrote |= seen.wrote;
                for day in seen.days.iter().chain(&seen.first) {
                    known.note(*day);
                }
            }
            prune(mine);
        }
        for entry in &other.trusted {
            self.reported.retain(|r| r != entry);
            if !self.trusted.contains(entry) {
                self.trusted.push(entry.clone());
            }
        }
        for entry in &other.reported {
            self.trusted.retain(|t| t != entry);
            if !self.reported.contains(entry) {
                self.reported.push(entry.clone());
            }
        }
        self.wrote_personal
            .extend(other.wrote_personal.iter().cloned());
        self.learnt_kept |= other.learnt_kept;
    }

    /// Whether nothing was learnt or chosen.
    pub(crate) fn is_empty(&self) -> bool {
        self.domains.is_empty()
            && self.mailboxes.is_empty()
            && self.trusted.is_empty()
            && self.reported.is_empty()
            && self.wrote_personal.is_empty()
            && !self.learnt_kept
    }

    /// What is left once the mail kept on the device is cleared: only the senders the user
    /// chose to trust or reported.
    pub fn forget(self) -> Self {
        Senders {
            trusted: self.trusted,
            reported: self.reported,
            ..Senders::default()
        }
    }

    pub fn set_own(&mut self, addresses: &[String]) {
        self.addresses = addresses
            .iter()
            .map(|address| address.trim().to_lowercase())
            .filter(|address| address.contains('@'))
            .collect();
        self.changed();
        let orgs: Vec<String> = addresses.iter().filter_map(|a| org_of(a)).collect();
        (self.provider, self.own) = orgs.into_iter().partition(|org| is_personal(org));
    }

    /// The people the user wrote to, by name and address (from their contacts).
    pub fn set_people<'a>(&mut self, people: impl IntoIterator<Item = (&'a str, &'a str)>) {
        self.people.clear();
        self.wrote_to.clear();
        for (name, address) in people {
            let address = address.trim().to_lowercase();
            if let Some(key) = name_key(name) {
                self.people.push((key, address.clone()));
            }
            self.wrote_to.insert(address);
        }
    }

    fn trusts(&self, address: &str, org: Option<&str>) -> bool {
        let address = address.trim().to_lowercase();
        !address.is_empty()
            && self
                .trusted
                .iter()
                .any(|t| *t == address || org.is_some_and(|org| t == org))
    }

    fn known(&self, org: &str) -> bool {
        self.own.iter().any(|o| o == org) || self.seen(org).is_some_and(Seen::known)
    }

    /// What is known of a domain, unless it was reported.
    fn seen(&self, org: &str) -> Option<&Seen> {
        self.domains
            .get(org)
            .filter(|_| !self.reported.iter().any(|r| r == org))
    }

    /// Whether `org` writes to the user from its own domain as a habit, so that mail in its
    /// name from a personal mailbox is out of character: a domain the user only wrote to, or
    /// their own, says nothing of that.
    fn writes_often(&self, org: &str) -> bool {
        self.provider.iter().any(|p| p == org)
            || self.seen(org).is_some_and(|seen| {
                Seen {
                    wrote: false,
                    ..seen.clone()
                }
                .known()
            })
    }

    /// Whether the user knew `org` from its own mail before `other`'s: the one that came later
    /// is the one that may pass for the first, never the other way round.
    fn known_before(&self, org: &str, other: &str) -> bool {
        let first = |org: &str| {
            let seen = self.seen(org)?;
            let oldest = *seen.days.last()?;
            Some(seen.first.map_or(oldest, |first| first.min(oldest)))
        };
        let settled =
            |org: &str| self.own.iter().any(|o| o == org) || self.provider.iter().any(|p| p == org);
        self.writes_often(org)
            && !settled(other)
            && !self.seen(other).is_some_and(|seen| seen.wrote)
            && match (first(org), first(other)) {
                (Some(org), Some(other)) => org < other,
                _ => false,
            }
    }

    /// The companies a sender may pass for: the user's own, their mail provider's, and the
    /// domains they know. Worked out the first time after a change.
    fn companies(&self) -> &[Company] {
        self.companies.get_or_init(|| {
            let known = self.domains.keys().filter(|org| self.known(org));
            self.own
                .iter()
                .chain(&self.provider)
                .chain(known)
                .filter_map(|org| Company::of(org))
                .collect()
        })
    }

    /// The domains, or the user's own, are about to change.
    fn changed(&mut self) {
        self.companies = OnceLock::new();
    }
}

/// Past the limit, the senders heard from longest ago go, never ones written to.
fn prune(heard: &mut HashMap<String, Seen>) {
    let mut lasts: Vec<i64> = heard
        .values()
        .filter(|s| !s.wrote)
        .map(Seen::last)
        .collect();
    if lasts.len() <= MOST_DOMAINS {
        return;
    }
    lasts.sort_unstable();
    let excess = lasts.len() - PRUNED_TO;
    if let Some(&cut) = lasts.get(excess.saturating_sub(1)) {
        heard.retain(|_, s| s.wrote || s.last() > cut);
    }
}

/// What a message holds that the checks read: from a message just read (`of_message`) or a
/// kept one (`of_header`).
pub struct Input<'a> {
    pub from: &'a Person,
    pub reply_to: Option<&'a Person>,
    pub attachments: &'a [Attachment],
    pub unsubscribe: Option<&'a str>,
    pub authenticity: Authenticity,
    pub signers: &'a [String],
    pub enforced: bool,
    pub proof: Proof,
    pub on_list: bool,
    /// Its conversation's subject, and its original HTML, when known: neither is in a
    /// `Header`, so whoever has them adds them.
    pub subject: &'a str,
    pub html: Option<&'a str>,
    pub blocks: &'a [Block],
    pub own_copy: bool,
    pub draft: bool,
    /// The user wrote to this sender in the same conversation (`answered`): a reply from the
    /// user clears them as one they write to.
    pub answered: bool,
}

/// Whether one of `mine` (the user's own messages in a conversation) went to `from`.
pub fn answered<'h>(from: &str, mine: impl IntoIterator<Item = &'h Header>) -> bool {
    let from = from.trim();
    !from.is_empty()
        && mine.into_iter().any(|h| {
            h.to.iter()
                .chain(&h.cc)
                .chain(&h.bcc)
                .any(|p| p.address.trim().eq_ignore_ascii_case(from))
        })
}

impl<'a> Input<'a> {
    pub fn of_message(m: &'a Message) -> Self {
        Input {
            from: &m.from,
            reply_to: m.reply_to.as_ref(),
            attachments: &m.attachments,
            unsubscribe: m.unsubscribe.as_deref(),
            authenticity: m.authenticity,
            signers: &m.signers,
            enforced: m.enforced,
            proof: m.proof,
            on_list: m.on_list,
            subject: "",
            html: m.html.as_deref(),
            blocks: &m.blocks,
            own_copy: m.own_copy,
            draft: m.draft,
            answered: false,
        }
    }

    pub fn of_header(h: &'a Header, blocks: &'a [Block]) -> Self {
        Input {
            from: &h.from,
            reply_to: h.reply_to.as_ref(),
            attachments: &h.attachments,
            unsubscribe: h.unsubscribe.as_deref(),
            authenticity: h.authenticity,
            signers: &h.signers,
            enforced: h.enforced,
            proof: h.proof,
            on_list: h.on_list,
            subject: "",
            html: None,
            blocks,
            own_copy: h.own_copy,
            draft: h.draft,
            answered: false,
        }
    }
}

/// What a message gives reason to warn about, weighed against `senders`. `None` for the
/// user's own mail and for nothing found (which never means safe).
pub fn check(message: &Input, senders: &Senders) -> Option<Verdict> {
    if message.own_copy || message.draft {
        return None;
    }
    let from = message.from.address.trim().to_lowercase();
    let from_org = org_of(&from);
    let personal = from_org.as_deref().is_some_and(is_personal);
    let trusted = senders.trusts(&from, from_org.as_deref());
    // Not one they reported since.
    let reported = senders.reported.contains(&entry_of(&from));
    let wrote_to = !reported
        && (message.answered
            || senders.wrote_to.contains(&from)
            || senders.wrote_personal.contains(&from));
    let familiar_mailbox = personal
        && senders.mailboxes.get(&from).is_some_and(Seen::known)
        && !senders.reported.contains(&from);
    let proven = |org: &str| message.signers.iter().any(|s| s == org);
    // Cleared of looking like someone else: the user's own domain, a domain they write to,
    // or an address they write to. Familiar mail alone never clears a look-alike: a patient
    // scammer can earn that.
    let cleared = match from_org.as_deref() {
        Some(org) if !personal => {
            wrote_to
                || senders.own.iter().any(|o| o == org)
                || senders.seen(org).is_some_and(|seen| seen.wrote)
        }
        Some(_) => wrote_to,
        None => false,
    };
    // New to the user: a domain without genuine mail on enough days, or someone at a personal
    // provider not heard from for weeks, trusted or written to.
    let new = match from_org.as_deref() {
        Some(org) if !personal => !cleared && !senders.known(org),
        Some(_) => !trusted && !wrote_to && !familiar_mailbox,
        None => false,
    };
    let forged = forged(message, senders);
    // What a disagreement between a name, an address and a link weighs: honest senders have
    // one every day, but not in mail that isn't shown to be theirs.
    let disagreement = if forged { QUIET } else { WEAK };
    let mut signs: Vec<(Sign, Weight)> = Vec::new();

    for file in message.attachments {
        let name = file.name.trim();
        let stranger = new && !trusted;
        let weight = if tricky_file(name) {
            STRONG
        } else if stranger && (is_program(name) || page_as_document(name)) {
            QUIET
        } else if stranger && is_page(name) {
            // Secure mail services and invoices come as web pages, and logos as pictures
            // of the same kind.
            disagreement
        } else {
            continue;
        };
        let name = file.name.clone();
        signs.push((Sign::RiskyFile { name }, weight));
    }
    // Trust is in the sender, not in whoever writes in their name.
    if trusted && !(forged && message.enforced) {
        return verdict(signs);
    }
    let listed = message.unsubscribe.is_some();
    if let (true, Some(org)) = (message.authenticity == Authenticity::Fail, &from_org) {
        // Strong when the domain itself says to refuse such mail, unless it came through a
        // list: anyone can add an unsubscribe link, so one that isn't known is still told.
        let weight = match (message.enforced, forged) {
            (true, true) if listed && !message.signers.is_empty() => QUIET,
            (true, true) => STRONG,
            _ => WEAK,
        };
        let domain = org.clone();
        signs.push((Sign::FailedChecks { domain }, weight));
    }
    let name = message.from.name.trim();
    // "Ana via DocuSign": a service writing for someone, not passing for anyone.
    let on_behalf = name.to_lowercase().split_whitespace().any(|w| w == "via");
    // A name that is only the mailbox's own ("acme" <acme@163.com>), as mail programs fill it
    // in when none is set, says nothing more than the address.
    let own_name = joined(name) == joined(from.split('@').next().unwrap_or_default());

    if let Some(inside) = address_in(name).filter(|_| !wrote_to && !on_behalf) {
        let inside_org = org_of(&inside);
        // The same company's other domain (`no-reply@clinicpay.com` from clinicpay-mail.com).
        let related = match (&inside_org, &from_org) {
            (Some(a), Some(b)) => {
                label(a) == label(b) || resembles(a, b).is_some() || resembles(b, a).is_some()
            }
            _ => false,
        };
        if inside_org != from_org && !related {
            // Services put the address of whom they write for in the name ("ana@acme.com"
            // shared a file). A personal mailbox writes for no one: there it is someone's
            // second address, which shares something with the first, or a borrowed one.
            let company = inside_org.as_deref().filter(|org| !is_personal(org));
            let weight =
                match company {
                    Some(org) if personal && new && !kindred(&inside, &from) => {
                        if senders.known(org) { STRONG } else { QUIET }
                    }
                    _ => disagreement,
                };
            let name = name.to_string();
            signs.push((Sign::AddressInName { name }, weight));
        }
    }

    // Someone the user writes to, by name, from a personal mailbox new to them. Most often
    // it is that person's own second one, and carries some of their name or of their usual
    // address.
    // A post to a mailing list is written to everyone on it: no one there is passing for the
    // user's friend to them.
    let to_user = !message.on_list;
    if let (true, true, true, false, Some(key)) = (to_user, personal, new, own_name, name_key(name))
    {
        let usual = || senders.people.iter().filter(|(k, _)| *k == key);
        let mailbox = joined(from.split('@').next().unwrap_or_default());
        let theirs = resembles_name(&key, from_org.as_deref())
            || key
                .split(' ')
                .any(|word| word.chars().count() >= 3 && mailbox.contains(word))
            || usual().any(|(_, address)| kindred(address, &from));
        if let (Some((_, usual)), false) = (usual().next(), theirs) {
            signs.push((
                Sign::KnownName {
                    name: name.to_string(),
                    address: from.clone(),
                    usual: usual.clone(),
                },
                QUIET,
            ));
        }
    }

    let links = links(message);
    let mut opened: Vec<String> = Vec::new();
    let allowed = allowances(message);
    for link in &links {
        let Some(url) = unwrapped(&link.href).and_then(|h| url::Url::parse(&h).ok()) else {
            continue;
        };
        match url.host() {
            Some(url::Host::Domain(_)) => {}
            // One that hides behind other words. Written out, it hides nothing, and a device
            // on the user's own network links to itself by number.
            Some(host) if new && public_address(&host) => {
                let opens = url.host_str().unwrap_or_default().to_string();
                if !link.text.contains(&opens) {
                    signs.push((Sign::NumberLink { opens }, STRONG));
                }
                continue;
            }
            _ => continue,
        }
        opened.extend(host_org(url.as_str()));
        if let Some((shown, opens)) = link_warning(&link.text, url.as_str(), &allowed) {
            if new && imitates(&shown, &opens) {
                // Someone proven to write from the very site shown gains nothing by faking
                // it: a slip in their signature.
                let theirs =
                    from_org.as_ref() == Some(&shown) && message.authenticity == Authenticity::Pass;
                let weight = if theirs { WEAK } else { STRONG };
                signs.push((Sign::LinkLookAlike { shown, opens }, weight));
            } else {
                signs.push((Sign::LinkMismatch { shown, opens }, WEAK));
            }
        }
    }
    opened.sort();
    opened.dedup();
    opened.truncate(MOST_SITES);

    // Who the message says it is: a company it links to or shows pictures from, named by the
    // sender; or a company the user knows, when the name is that company and no one else
    // ("PayPal", "PayPal Support", never "Mark Chase").
    let pictured: Vec<String> = images(message).filter_map(|src| host_org(&src)).collect();
    let linked = |org: &str| {
        Some(org) != from_org.as_deref()
            && !is_personal(org)
            && opened.iter().chain(&pictured).any(|l| l == org)
    };
    // None for a sender they write to, who passes for no one.
    let known: &[Company] = if cleared { &[] } else { senders.companies() };
    let name_words = words(name);
    let sender_words = plain_words(name);
    let named = |org: &str| name_words.iter().any(|w| *w == skeleton(&label(org)));
    let claimable = |org: &str| {
        label(org).chars().count() >= SHORTEST_NAME
            && Some(org) != from_org.as_deref()
            && !proven(org)
    };
    let claimed = (!wrote_to && !familiar_mailbox && !on_behalf && !own_name)
        .then(|| {
            known
                .iter()
                .find(|c| names_company(&sender_words, &c.name) && claimable(&c.org))
                .map(|c| c.org.as_str())
                .or_else(|| {
                    opened
                        .iter()
                        .chain(&pictured)
                        .map(String::as_str)
                        .find(|org| linked(org) && claimable(org) && named(org))
                })
                .map(str::to_string)
        })
        .flatten();
    if let Some(site) = &claimed {
        let known = known.iter().any(|c| c.org == *site);
        let (name, site) = (name.to_string(), site.clone());
        match &from_org {
            None => signs.push((Sign::UnreadableSender { name, site }, STRONG)),
            Some(_) if personal && message.on_list => {}
            Some(_) if personal => {
                // A company that always writes from its own domain doesn't turn to a personal
                // mailbox; a small one may well have nothing else.
                let weight = if senders.writes_often(&site) {
                    QUIET
                } else {
                    disagreement
                };
                let address = from.clone();
                signs.push((
                    Sign::PersonalMailbox {
                        name,
                        address,
                        site,
                    },
                    weight,
                ));
            }
            Some(org) if new && known && !official(Some(org)) => {
                let domain = org.clone();
                // Quiet once the mail asks about an account, or was checked and isn't shown
                // to be the sender's.
                let unproven = matches!(message.proof, Proof::Nothing | Proof::Elsewhere);
                let asks = stranger::asks(&crate::contacts::fold(message.subject))
                    || stranger::asks(&crate::contacts::fold(&name));
                // One that holds the company's name is its other domain far more often.
                let own = skeleton(&label(&domain)).contains(&skeleton(&label(&site)));
                let weight = if !own && (asks || unproven) {
                    QUIET
                } else {
                    disagreement
                };
                signs.push((Sign::ClaimsCompany { name, domain, site }, weight));
            }
            Some(_) => {}
        }
    }

    // A company named, and every link that isn't its own goes to a page anyone can make. Not
    // when that page is under the company's very name (a shop's `acme.myshopify.com`), nor
    // beside a site of the sender's own: files and pictures are kept on such services.
    if let (Some(site), true) = (&claimed, new || from_org.is_none()) {
        let mut elsewhere = opened.iter().filter(|org| *org != site).peekable();
        let first = elsewhere.peek().map(|org| org.to_string());
        let all = elsewhere.all(|org| hosted(org) && label(org) != label(site));
        if let (Some(opens), true) = (first, all) {
            let weight = if senders.known(site) { STRONG } else { QUIET };
            let site = site.clone();
            signs.push((Sign::HostedPage { site, opens }, weight));
        }
    }

    // The domain itself, against the companies the user knows. The same name in look-alike
    // letters needs nothing more; anything looser needs the message to pass for that company,
    // by its name or its pictures.
    let unknown = claimed
        .as_deref()
        .filter(|site| !known.iter().any(|c| c.org == *site))
        .and_then(Company::of);
    let known = || known.iter().chain(&unknown);
    if let (false, false, Some(org)) = (
        cleared || official(from_org.as_deref()),
        personal,
        &from_org,
    ) {
        let domain = Named::of(org);
        // A disguise is there to send the reader somewhere else. Proven mail that can be
        // unsubscribed from and only opens the genuine site is that company's own.
        let sends_home = |company: &Company| {
            message.proof == Proof::Sender
                && listed
                && !opened.is_empty()
                && opened.iter().all(|site| *site == company.org)
        };
        let found = known()
            .filter(|company| {
                company.org != *org
                    && !proven(&company.org)
                    && !senders.known_before(org, &company.org)
            })
            .filter_map(|company| {
                let sign = domain.resembles(company)?;
                let shown = name_words.contains(&company.name) || pictured.contains(&company.org);
                let weight = match &sign {
                    Sign::LookAlike { .. } if sends_home(company) => return None,
                    Sign::LookAlike { .. } if domain.name == company.name => STRONG,
                    Sign::LookAlike { .. } if shown => STRONG,
                    Sign::LookAlike { .. } => return None,
                    Sign::NameInDomain { .. } if new => {
                        match (lure(&domain.name, &company.name), shown) {
                            (Lure::Asks, true) => STRONG,
                            (Lure::Asks, false) | (Lure::Official, true) => QUIET,
                            (_, true) => disagreement,
                            _ => return None,
                        }
                    }
                    _ if new && shown => disagreement,
                    _ => return None,
                };
                Some((sign, weight))
            })
            .max_by_key(|(_, weight)| match weight {
                Some(Level::Strong) => 2,
                Some(Level::Quiet) => 1,
                None => 0,
            });
        signs.extend(found);
    }

    // Where a stranger's links lead, whatever their text says: a button to a disguised site.
    if new {
        for org in &opened {
            if Some(org) == from_org.as_ref() || senders.known(org) || is_personal(org) {
                continue;
            }
            let site = Named::of(org);
            if let Some(company) =
                known().find(|company| company.org != *org && site.disguised(company))
            {
                signs.push((
                    Sign::OpensLookAlike {
                        like: company.org.to_string(),
                        opens: org.clone(),
                    },
                    STRONG,
                ));
            }
        }
    }

    if let Some(reply) = message.reply_to {
        let address = reply.address.trim().to_lowercase();
        if !listed && org_of(&address) != from_org && !address.is_empty() {
            signs.push((Sign::RepliesElsewhere { address }, WEAK));
        }
    }
    // The message as a whole, from someone the user doesn't know.
    if new || from_org.is_none() {
        let found = stranger::signs(message, senders);
        signs.extend(found.into_iter().map(|sign| (sign, QUIET)));
    }
    if let (true, false, false, Some(org)) = (new, personal, signs.is_empty(), &from_org) {
        let domain = org.clone();
        signs.push((Sign::FirstFromDomain { domain }, WEAK));
    }
    verdict(signs)
}

/// Whether a message failed the checks on where it came from, and was not passed on by a
/// service the user gets mail from (a mailing list or forwarding, which break those checks
/// and sign it anew). One kept before its checks were read whole (`Proof::Unread`, which a
/// failed one never is) isn't said to be: who signed it isn't known.
fn forged(message: &Input, senders: &Senders) -> bool {
    message.authenticity == Authenticity::Fail
        && message.proof != Proof::Unread
        && !message.signers.iter().any(|s| senders.known(s))
}

/// For a reply to a message: the address its replies go to (Reply-To), when that is
/// somewhere new, so the composer can say so and offer the sender's own address. Not for
/// list mail, an address the user wrote to or trusts, or a company's domain they know.
pub fn replies_elsewhere(message: &Input, senders: &Senders) -> Option<String> {
    if message.own_copy || message.draft || message.unsubscribe.is_some() {
        return None;
    }
    let address = message.reply_to?.address.trim().to_lowercase();
    let from = message.from.address.trim().to_lowercase();
    if address.is_empty() || address == from {
        return None;
    }
    let org = org_of(&address);
    let personal = org.as_deref().is_none_or(is_personal);
    if !personal && org == org_of(&from) {
        return None;
    }
    let known = !personal && org.as_deref().is_some_and(|org| senders.known(org));
    let wrote = senders.wrote_to.contains(&address) || senders.wrote_personal.contains(&address);
    (!known && !wrote && !senders.trusts(&address, org.as_deref())).then_some(address)
}

/// The sites a message's links may open whatever their text shows: the sender's domain, the
/// domains that signed it and its unsubscribe link's (a mail service's click tracking).
fn allowances(message: &Input) -> Vec<String> {
    org_of(message.from.address.trim())
        .into_iter()
        .chain(message.signers.iter().cloned())
        .chain(message.unsubscribe.and_then(host_org))
        .collect()
}

/// For a click on a link in a message: the sites it may open without asking
/// (`link_warning`). `None` when no click in it should ask: the user's own mail, and senders
/// they trust.
pub fn link_allowances(message: &Input, senders: &Senders) -> Option<Vec<String>> {
    if message.own_copy || message.draft {
        return None;
    }
    let from = message.from.address.trim().to_lowercase();
    let forged = message.enforced && forged(message, senders);
    if !forged && senders.trusts(&from, org_of(&from).as_deref()) {
        return None;
    }
    Some(allowances(message))
}

/// The site a link's text shows and the other one it opens, when its text is a web address
/// and it opens a site that is neither that one nor one of `allowed` (`link_allowances`).
pub fn link_warning(text: &str, href: &str, allowed: &[String]) -> Option<(String, String)> {
    link_mismatch(text, href).filter(|(_, opens)| !allowed.contains(opens))
}

/// Whether a domain is under an ending only governments, schools or armed forces get
/// (`usps.gov`, `ox.ac.uk`): no one registers one to pass for a company.
fn official(org: Option<&str>) -> bool {
    org.and_then(|org| psl::suffix(org.as_bytes()))
        .and_then(|s| std::str::from_utf8(s.as_bytes()).ok().map(str::to_string))
        .is_some_and(|suffix| {
            suffix
                .split('.')
                .any(|part| matches!(part, "gov" | "edu" | "mil" | "ac" | "gob" | "gouv"))
        })
}

/// Whether a domain is one only a government or its armed forces get.
fn is_government(org: &str) -> bool {
    psl::suffix(org.as_bytes())
        .and_then(|s| std::str::from_utf8(s.as_bytes()).ok().map(str::to_string))
        .is_some_and(|suffix| {
            suffix
                .split('.')
                .any(|part| matches!(part, "gov" | "mil" | "gob" | "gouv" | "govt"))
        })
        || matches!(org, "europa.eu" | "gc.ca")
}

/// Whether a link's real site `opens` is made to pass for the one its text shows: the same
/// name in look-alike letters, a letter or two off, or with `www` run into it (`wwwexample.com`).
pub fn imitates(shown: &str, opens: &str) -> bool {
    if shown == opens {
        return false;
    }
    let (a, b) = (skeleton(&label(opens)), skeleton(&label(shown)));
    if a == b
        || a.strip_prefix("www")
            .is_some_and(|rest| rest.trim_start_matches('-') == b)
    {
        return true;
    }
    matches!(resembles(opens, shown), Some(Sign::LookAlike { .. }))
}

/// For a click: a link whose text shows one site and that opens a look-alike of it
/// (`imitates`), whatever the message. The rest of `link_warning` is asked only in mail
/// already warned about.
pub fn link_imitation(text: &str, href: &str, allowed: &[String]) -> Option<(String, String)> {
    link_warning(text, href, allowed).filter(|(shown, opens)| imitates(shown, opens))
}

/// Whether mail counts toward its sender's history (`Senders::heard`): it passed DMARC, or
/// didn't fail and the user's provider proves it came from the From address's organisation
/// (`Proof::Sender`: DKIM or SPF passed for it, as DMARC asks), or is from a personal
/// mailbox and didn't fail. Some providers write no DMARC result, and some personal ones
/// publish no policy, so their mail never passes; what is learnt at a personal provider is
/// only the name a mailbox goes by.
pub fn teaches(address: &str, authenticity: Authenticity, proof: Proof) -> bool {
    match authenticity {
        Authenticity::Pass => !address.trim().is_empty(),
        Authenticity::Unknown => {
            proof == Proof::Sender && !address.trim().is_empty()
                || org_of(address).as_deref().is_some_and(is_personal)
        }
        Authenticity::Fail => false,
    }
}

/// What the mail kept on a device tells of the people in it (`kept`).
#[derive(Debug, Default)]
pub struct Kept {
    /// The senders whose mail counts (`teaches`), each with when the server took it in.
    pub heard: Vec<(String, i64)>,
    /// Everyone the user wrote to, each once, in lowercase.
    pub wrote: Vec<String>,
}

/// What the account's history of senders learns from mail already on the device
/// (`Senders::learn_kept`): from the conversations `db` keeps in `views`, who genuine mail
/// came from, and who the user's latest message in each went to (one in Sent: anyone can
/// write the user's address in From); from Sent, who it went to. At most `most`
/// conversations a view, each view read once. Blocking (disk).
pub fn kept(
    db: &crate::mailstore::MailStore,
    own: &[String],
    views: &[crate::mail::View],
    most: usize,
) -> anyhow::Result<Kept> {
    let mine = |address: &str| own.iter().any(|o| o.eq_ignore_ascii_case(address.trim()));
    let mut heard = Vec::new();
    let mut wrote = HashSet::new();
    for view in std::iter::once(&crate::mail::View::Sent).chain(views) {
        let sent = *view == crate::mail::View::Sent;
        let mut cursor: Option<String> = None;
        let mut taken = 0;
        loop {
            let page = db.page(*view, None, cursor.as_deref(), 500)?;
            taken += page.rows.len();
            for row in &page.rows {
                if !sent && teaches(&row.sender_address, row.authenticity, row.proof) {
                    // When the server took it in: the message's own date is the sender's.
                    heard.extend(row.arrived_ms.map(|at| (row.sender_address.clone(), at)));
                }
                if sent || row.labels.iter().any(|l| l == "SENT") {
                    let to = row.cast.recipients.iter();
                    wrote.extend(to.map(|p| p.address.trim().to_lowercase()));
                }
            }
            cursor = page.cursor;
            if cursor.is_none() || page.at_edge || page.rows.is_empty() || taken >= most {
                break;
            }
        }
    }
    let mut wrote: Vec<_> = wrote
        .into_iter()
        .filter(|a| a.contains('@') && !mine(a))
        .collect();
    wrote.sort();
    Ok(Kept { heard, wrote })
}

/// Whether a sender's name (`words`, as `plain_words` gives them) is a company's, `name` (a
/// skeleton: `paypal`), and nothing else but words a company's mail goes by ("PayPal", "Pay
/// Pal", "PayPal Customer Service"): not a person who happens to share the name ("Mark
/// Chase").
fn names_company(words: &[String], name: &str) -> bool {
    (1..=3.min(words.len())).any(|len| {
        (0..=words.len() - len).any(|start| {
            words[start..start + len]
                .iter()
                .try_fold(name, |rest, word| rest.strip_prefix(word.as_str()))
                == Some("")
                && words
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i < start || *i >= start + len)
                    .all(|(_, w)| {
                        w.chars().count() <= 2 || SERVICE_WORDS.iter().any(|s| skeleton(s) == *w)
                    })
        })
    })
}

/// The words of a sender's name, as skeletons.
fn plain_words(name: &str) -> Vec<String> {
    skeleton(name)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// Words a company's mail goes by beside its name. Only ever narrows `names_company`.
const SERVICE_WORDS: &[&str] = &[
    "account",
    "accounts",
    "admin",
    "alert",
    "alerts",
    "app",
    "bank",
    "billing",
    "care",
    "center",
    "centre",
    "com",
    "corp",
    "customer",
    "customers",
    "delivery",
    "department",
    "dept",
    "desk",
    "express",
    "from",
    "help",
    "helpdesk",
    "id",
    "inc",
    "info",
    "llc",
    "ltd",
    "mail",
    "member",
    "members",
    "net",
    "news",
    "noreply",
    "notice",
    "notices",
    "notification",
    "notifications",
    "official",
    "online",
    "order",
    "orders",
    "pay",
    "payment",
    "payments",
    "premium",
    "reply",
    "rewards",
    "secure",
    "security",
    "service",
    "services",
    "shop",
    "store",
    "support",
    "team",
    "the",
    "update",
    "updates",
    "verify",
    "verification",
    "via",
    "wallet",
];

/// A person's name as compared between messages: its words as skeletons, when there are at
/// least two of them (one name alone is shared by too many).
fn name_key(name: &str) -> Option<String> {
    if name.contains('@') {
        return None;
    }
    let words: Vec<String> = skeleton(name)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 2)
        .map(str::to_string)
        .collect();
    (words.len() >= 2).then(|| words.join(" "))
}

/// The verdict on signs with their weights, if any of them warns: the strongest first.
fn verdict(mut signs: Vec<(Sign, Weight)>) -> Option<Verdict> {
    let rank = |weight: &Weight| match weight {
        Some(Level::Strong) => 0,
        Some(Level::Quiet) => 1,
        None => 2,
    };
    signs.sort_by_key(|(_, weight)| rank(weight));
    let level = signs.first()?.1?;
    let mut told: Vec<Sign> = Vec::with_capacity(signs.len());
    for (sign, _) in signs {
        if told.len() >= MOST_SIGNS {
            break;
        }
        if !told.contains(&sign) {
            told.push(sign);
        }
    }
    Some(Verdict { level, signs: told })
}

/// How `org` resembles `known` (both organisational domains), if it does.
fn resembles(org: &str, known: &str) -> Option<Sign> {
    Company::of(known).and_then(|known| Named::of(org).resembles(&known))
}

/// A domain compared with many companies: its name (`label`), and that as a skeleton.
struct Named<'a> {
    org: &'a str,
    label: String,
    name: String,
    length: usize,
    letters: u64,
}

impl<'a> Named<'a> {
    fn of(org: &'a str) -> Self {
        let label = label(org);
        let name = skeleton(&label);
        Named {
            org,
            length: name.chars().count(),
            letters: letters(&name),
            label,
            name,
        }
    }

    fn resembles(&self, known: &Company) -> Option<Sign> {
        let sign = |make: fn(String, String) -> Sign| {
            Some(make(self.org.to_string(), known.org.to_string()))
        };
        if self.label == known.label {
            return sign(|domain, like| Sign::OtherEnding { domain, like });
        }
        if own_words(&self.label, &known.label) {
            return None;
        }
        let length = known.length;
        let close = match length {
            n if n >= 10 => 2,
            n if n >= 5 => 1,
            _ => 0,
        };
        if self.name == known.name
            || close > 0
                && self.length.abs_diff(length) <= close
                // Each letter changed takes one kind out at most, and puts one in: most
                // names are told apart so, without going through their letters.
                && (self.letters ^ known.letters).count_ones() as usize <= 2 * close
                && distance(&self.name, &known.name) <= close
        {
            return sign(|domain, like| Sign::LookAlike { domain, like });
        }
        if self.name.contains('-') && self.name.split('-').any(|part| part == known.name)
            || length >= 5
                && (self.name.starts_with(&known.name) || self.name.ends_with(&known.name))
        {
            return sign(|domain, like| Sign::NameInDomain { domain, like });
        }
        None
    }

    /// Whether this site is made to pass for `company`: its name in look-alike letters, or
    /// joined to a word that asks for a sign-in (`paypa1.com`, `verify-paypal.com`,
    /// `paypal-login.web.app`). Nothing looser: sites an ordinary message links to are near
    /// one name or another by chance.
    fn disguised(&self, company: &Company) -> bool {
        if self.name == company.name {
            return self.label != company.label && !own_words(&self.label, &company.label);
        }
        self.name.contains(&company.name)
            && matches!(self.resembles(company), Some(Sign::NameInDomain { .. }))
            && lure(&self.name, &company.name) == Lure::Asks
    }
}

/// A company a message may pass for, with its domain's name (`label`) and that name as
/// `skeleton` gives it.
#[derive(Clone, Debug)]
struct Company {
    org: String,
    label: String,
    name: String,
    length: usize,
    letters: u64,
}

impl Company {
    fn of(org: &str) -> Option<Self> {
        let label = label(org);
        (label.chars().count() >= SHORTEST_NAME).then(|| {
            let name = skeleton(&label);
            Company {
                org: org.to_string(),
                length: name.chars().count(),
                letters: letters(&name),
                name,
                label,
            }
        })
    }
}

/// Whether two short names are only words of their own that `skeleton` can't tell apart:
/// plain letters, with `i` in one where the other has `l` (`mail`, `mall`).
fn own_words(one: &str, other: &str) -> bool {
    one != other
        && one.len() < SHORTEST_SWAP
        && one.len() == other.len()
        && one
            .bytes()
            .chain(other.bytes())
            .all(|b| b.is_ascii_alphabetic())
        && one
            .bytes()
            .zip(other.bytes())
            .all(|(a, b)| a == b || matches!((a, b), (b'i', b'l') | (b'l', b'i')))
}

/// What a domain adds to the company's name it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lure {
    /// Something for the user to do about their account ("verify", "login", "unlock").
    Asks,
    /// An office that has to do with it ("support", "billing"): some companies do run such a
    /// domain.
    Official,
    /// Anything else ("mail", "news", "invoices"): how companies name their second domains.
    Plain,
}

/// The words of `Lure::Asks` and `Lure::Official`, in the languages scams come in most.
const ASKS: &[&str] = &[
    "verify",
    "verified",
    "verification",
    "login",
    "logon",
    "signin",
    "signon",
    "unlock",
    "unlocked",
    "suspended",
    "suspension",
    "reactivate",
    "reactivation",
    "restore",
    "recover",
    "recovery",
    "validate",
    "validation",
    "password",
    "confirm",
    "verificar",
    "verificacion",
    "verificacao",
    "verifizieren",
    "verifizierung",
    "anmelden",
    "anmeldung",
    "passwort",
    "connexion",
    "acceso",
    "accesso",
    "verifica",
    "conferma",
];
const OFFICIAL: &[&str] = &[
    "secure",
    "security",
    "support",
    "helpdesk",
    "account",
    "accounts",
    "billing",
    "payment",
    "payments",
    "refund",
    "refunds",
    "claims",
    "alert",
    "alerts",
    "protection",
    "sicherheit",
    "securite",
    "seguridad",
    "sicurezza",
    "konto",
    "compte",
    "cuenta",
];

/// What a domain's name adds to the `company`'s inside it (both skeletons).
fn lure(name: &str, company: &str) -> Lure {
    let rest = name.replacen(company, "-", 1);
    let has = |list: &[&str]| {
        rest.split(|c: char| !c.is_alphabetic())
            .filter(|word| !word.is_empty())
            .any(|word| {
                list.iter().map(|w| skeleton(w)).any(|lure| {
                    word == lure
                        || lure.len() >= 5 && (word.starts_with(&lure) || word.ends_with(&lure))
                })
            })
    };
    // An order's confirmation is no request to confirm.
    if has(ASKS) && !rest.contains(&skeleton("confirmation")) {
        Lure::Asks
    } else if has(OFFICIAL) {
        Lure::Official
    } else {
        Lure::Plain
    }
}

/// Whether a sender's name (`key`, as `name_key` gives it) is that of the provider they
/// write from ("The Fastmail Team" from fastmail.com).
fn resembles_name(key: &str, org: Option<&str>) -> bool {
    org.is_some_and(|org| {
        let provider = skeleton(&label(org));
        key.split(' ').any(|word| word == provider)
    })
}

/// Whether two addresses look to be one person's or one business's: a part of the first
/// (its name, or its company's) is in the second's name, or the other way round.
fn kindred(one: &str, other: &str) -> bool {
    let parts = |address: &str| -> Vec<String> {
        let (local, _) = address.split_once('@').unwrap_or((address, ""));
        skeleton(local)
            .split(|c: char| !c.is_alphabetic())
            .filter(|p| p.chars().count() >= 3)
            .map(str::to_string)
            .collect()
    };
    let company = org_of(one).map(|org| skeleton(&label(&org)));
    let (first, second) = (parts(one), parts(other));
    let whole = second.concat();
    first
        .iter()
        .chain(&company)
        .any(|p| p.chars().count() >= 3 && whole.contains(p.as_str()))
        || second.iter().any(|p| first.concat().contains(p.as_str()))
}

/// Text as one word: its letters and digits as `skeleton` gives them.
fn joined(text: &str) -> String {
    skeleton(text)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// Whether a number address is on the internet, not on a home or office network or the
/// computer itself.
fn public_address(host: &url::Host<&str>) -> bool {
    match host {
        url::Host::Ipv4(ip) => {
            let shared = ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]);
            !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || shared)
        }
        url::Host::Ipv6(ip) => {
            !(ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local())
        }
        url::Host::Domain(_) => false,
    }
}

/// A web page named as a document (`invoice.pdf.html`).
fn page_as_document(name: &str) -> bool {
    is_page(name)
        && name
            .trim()
            .rsplit_once('.')
            .and_then(|(stem, _)| extension(stem))
            .is_some_and(|inner| DOCUMENTS.contains(&inner.trim()))
}

struct Link {
    text: String,
    href: String,
}

/// The web links of what the sender wrote: not of the older messages quoted under it, whose
/// links are someone else's (`link_imitation` still asks before one of those opens).
fn links(message: &Input) -> Vec<Link> {
    let own = crate::quoted::written(message.blocks);
    message
        .blocks
        .iter()
        .take(own)
        .filter(|b| b.quote == 0)
        .flat_map(|b| {
            b.spans.iter().filter_map(|s| {
                let href = s.link.as_ref()?;
                on_web(href).then(|| Link {
                    text: b
                        .text
                        .get(s.range.clone())
                        .unwrap_or_default()
                        .trim()
                        .to_string(),
                    href: href.clone(),
                })
            })
        })
        .collect()
}

/// Whether an address is a web page's, however its scheme is written (`HTTPS://`).
fn on_web(href: &str) -> bool {
    url::Url::parse(href.trim()).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

fn images<'a>(message: &'a Input) -> impl Iterator<Item = String> + 'a {
    message.blocks.iter().filter_map(|b| match &b.kind {
        Kind::Image { src, .. } if on_web(src) => Some(src.clone()),
        _ => None,
    })
}

/// The destination a security gateway or redirect wraps, where it says it plainly; else the
/// link itself.
fn unwrapped(href: &str) -> Option<String> {
    let url = url::Url::parse(href).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    let param = if host.ends_with("safelinks.protection.outlook.com") {
        "url"
    } else if host == "www.google.com" || host == "google.com" {
        if url.path() != "/url" {
            return Some(href.to_string());
        }
        "q"
    } else if host == "urldefense.proofpoint.com" || host == "l.facebook.com" {
        "u"
    } else if host == "linkprotect.cudasvc.com" {
        "a"
    } else {
        return Some(href.to_string());
    };
    url.query_pairs()
        .find(|(k, _)| k == param)
        .map(|(_, v)| v.into_owned())
        .filter(|v| on_web(v))
        .or_else(|| Some(href.to_string()))
}

/// The site a link's text shows and the other one it opens (organisational domains), when
/// its text is itself a web address and the link goes elsewhere: not to that site under
/// another ending, nor through a gateway `unwrapped` reads (`link_warning` also lets the
/// sender's own sites through).
pub fn link_mismatch(text: &str, href: &str) -> Option<(String, String)> {
    let href = unwrapped(href)?;
    let (shown, opens) = (shown_org(text)?, host_org(&href)?);
    // Not a redirect that names the shown site in its address: anyone can write that.
    (shown != opens && label(&shown) != label(&opens)).then_some((shown, opens))
}

/// The organisational domain a link's text shows, when the text is itself a web address.
fn shown_org(text: &str) -> Option<String> {
    let text = text.trim().trim_end_matches(['/', '.', ',', ')']);
    if text.contains(char::is_whitespace) || !text.contains('.') || text.contains('@') {
        return None;
    }
    let with_scheme = if text.contains("://") {
        text.to_string()
    } else {
        format!("https://{text}")
    };
    let url = url::Url::parse(&with_scheme).ok()?;
    // The text must be the address, not a word with a dot in it ("Inc."): a known ending.
    host_org(url.as_str())
}

fn host_org(href: &str) -> Option<String> {
    let url = url::Url::parse(href.trim()).ok()?;
    match url.host()? {
        url::Host::Domain(domain) => organisation(domain),
        _ => None,
    }
}

/// Whether `org` is a name under a suffix where anyone can make their own (`web.app`).
fn hosted(org: &str) -> bool {
    psl::suffix(org.as_bytes()).is_some_and(|s| s.typ() == Some(psl::Type::Private))
}

fn org_of(address: &str) -> Option<String> {
    let (_, domain) = address.trim().rsplit_once('@')?;
    let domain = domain.trim_end_matches('>');
    organisation(domain).or_else(|| {
        // A service whose users get names under its own domain, writing or lending
        // addresses from that domain itself (`ana@iki.fi`).
        let domain = crate::mail::ascii_domain(domain)?;
        let whole = psl::suffix(domain.as_bytes())?;
        (whole.is_known()
            && whole.typ() == Some(psl::Type::Private)
            && whole.as_bytes().len() == domain.len())
        .then_some(domain)
    })
}

/// An organisational domain's name before its public suffix, in Unicode (`shop` for
/// `shop.co.uk`, `pаypal` for its `xn--` form).
fn label(org: &str) -> String {
    let suffix = psl::suffix(org.as_bytes())
        .map(|s| s.as_bytes().len())
        .unwrap_or(0);
    let ascii_label = match &org[..org.len().saturating_sub(suffix + 1)] {
        // A service's own domain (`org_of`).
        "" => org.split('.').next().unwrap_or(org),
        label => label,
    };
    if !ascii_label.contains("xn--") {
        return ascii_label.to_string();
    }
    let unicode = url::quirks::domain_to_unicode(org);
    unicode.split('.').next().unwrap_or(ascii_label).to_string()
}

/// Text with letters that look alike made the same: accents off, Cyrillic and Greek
/// look-alikes, digits written for letters, `rn` for `m`.
fn skeleton(text: &str) -> String {
    let folded = crate::contacts::fold(text);
    let mapped: String = folded
        .chars()
        .map(|c| match c {
            'а' => 'a',
            'е' | 'ё' => 'e',
            'о' | 'ο' | '0' => 'o',
            'р' | 'ρ' => 'p',
            'с' | 'ϲ' => 'c',
            'х' | 'χ' => 'x',
            'у' => 'y',
            'i' | 'і' | 'ı' | 'ι' | '1' | 'l' | '|' => 'l',
            'ѕ' => 's',
            'ј' => 'j',
            'ԁ' => 'd',
            'ν' => 'v',
            'κ' | 'к' => 'k',
            'т' | 'τ' => 't',
            'н' | 'η' => 'n',
            'м' => 'm',
            'в' | 'β' => 'b',
            '5' => 's',
            '3' => 'e',
            '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}' => '\0',
            other => other,
        })
        .filter(|c| *c != '\0')
        .collect();
    mapped.replace("rn", "m").replace("vv", "w")
}

/// The words of a sender's name, as skeletons, with the whole name run together as one more
/// (`Pay Pal` and `PayPal` both give `paypal`).
fn words(name: &str) -> Vec<String> {
    let mut words = plain_words(name);
    let joined: String = words.concat();
    if words.len() > 1 {
        words.push(joined);
    }
    words
}

fn address_in(name: &str) -> Option<String> {
    name.split(|c: char| c.is_whitespace() || "<>()\"'[]".contains(c))
        .find(|w| w.contains('@') && w.contains('.'))
        .map(|w| w.to_lowercase())
}

const PROGRAMS: &[&str] = &[
    "exe", "scr", "pif", "bat", "cmd", "js", "jse", "vbs", "vbe", "wsf", "hta", "lnk", "msi",
    "jar", "ps1", "iso", "img", "vhd", "app", "dmg", "pkg", "apk",
];
const PAGES: &[&str] = &["html", "htm", "shtml", "xhtml", "svg"];
/// The kinds a program is dressed up as (`invoice.pdf.exe`).
const DOCUMENTS: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "csv", "ppt", "pptx", "rtf", "txt", "odt", "ods", "jpg",
    "jpeg", "png", "gif", "heic", "mp3", "mp4", "wav", "zip",
];

fn extension(name: &str) -> Option<String> {
    let (_, ext) = name.trim().rsplit_once('.')?;
    Some(ext.to_ascii_lowercase())
}

/// A program named to pass for a document: behind one's extension (`invoice.pdf.exe`, also
/// the old `.com`), or with its own turned round by a mark that reverses the text after it.
/// The mark alone is nothing: names in Arabic and Hebrew hold them.
fn tricky_file(name: &str) -> bool {
    let Some(ext) = extension(name) else {
        return false;
    };
    let program = PROGRAMS.contains(&ext.as_str());
    if name.contains(['\u{202e}', '\u{202d}']) && (program || PAGES.contains(&ext.as_str())) {
        return true;
    }
    let stem = &name.trim()[..name.trim().len() - ext.len() - 1];
    (program || ext == "com")
        && extension(stem).is_some_and(|inner| DOCUMENTS.contains(&inner.trim()))
}

fn is_program(name: &str) -> bool {
    extension(name).is_some_and(|ext| PROGRAMS.contains(&ext.as_str()))
}

fn is_page(name: &str) -> bool {
    extension(name).is_some_and(|ext| PAGES.contains(&ext.as_str()))
}

/// The kinds of letters in `name`, a bit each (some share one).
fn letters(name: &str) -> u64 {
    name.chars()
        .fold(0, |kinds, c| kinds | 1 << (c as u32 % 64))
}

/// Edit distance, by characters.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitution = previous + usize::from(ca != *cb);
            previous = row[j + 1];
            row[j + 1] = substitution.min(row[j] + 1).min(row[j + 1] + 1);
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests;
