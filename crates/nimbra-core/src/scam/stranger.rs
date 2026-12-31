//! What a stranger's message says of itself, beyond the names `check` compares: whether it
//! ever shows who sent it, what it hides, and what it asks for in the user's own name.
//! Measured on public scam and honest mail; every sign here is `Level::Quiet`.
//!
//! A sign answers for all honest mail, not for the mail it was found with. Mail that
//! nothing proves is one: a company's mail filter breaks the proof of honest senders every
//! day, so it is only ever weighed beside something else.

use super::page::Page;
use super::{Input, Senders, Sign, is_government, is_personal, label, org_of, unwrapped};
use crate::contacts::fold;
use crate::mail::{Authenticity, Proof};

/// Hidden text a layout or a mail service leaves behind is far less than this.
const WALL_OF_TEXT: usize = 10_000;
/// A mailing links to many places; a trap sends its reader to one.
const MANY_LINKS: usize = 5;
/// How far into a message its greeting and its asking are read.
const OPENING_CHARS: usize = 700;
const ASKING_CHARS: usize = 1500;
/// A message of fewer letters than this around a picture is the picture.
const FEW_LETTERS: usize = 100;

/// Mail services that sign with their own domain and count clicks through it: a link to
/// them is not one to the sender, nor does it tell where it leads.
const SENDING_SERVICES: &[&str] = &["amazonses.com", "sendgrid.net", "mailgun.org"];

/// What `signs` weighs, read once from a message.
struct Facts<'a> {
    message: &'a Input<'a>,
    from: String,
    org: Option<String>,
    name: String,
    page: Page,
    /// The web links' sites (organisational domains, or bare hosts).
    opened: Vec<String>,
    /// Different addresses among them.
    links: usize,
    /// All a reader sees, folded: sender's name, subject and text; and run together.
    seen: String,
    run: String,
    /// The text alone, folded.
    text: String,
}

pub(super) fn signs(message: &Input, senders: &Senders) -> Vec<Sign> {
    let facts = Facts::of(message);
    let mut found = Vec::new();
    let mut add = |sign: Option<Sign>| found.extend(sign);
    add(facts.nameless());
    add(facts.wall());
    add(facts.impossible());
    add(facts.odd_letters());
    add(facts.your_name(senders));
    add(facts.mailbox_notice(senders));
    add(facts.greets_by_address(senders));
    add(facts.only_picture());
    found
}

impl<'a> Facts<'a> {
    fn of(message: &'a Input<'a>) -> Self {
        let page = match message.html {
            Some(html) => super::page::read(html),
            None => plain(message),
        };
        let from = message.from.address.trim().to_lowercase();
        let mut hrefs: Vec<String> = page
            .links
            .iter()
            .filter_map(|link| unwrapped(&link.href))
            .filter(|href| super::on_web(href))
            .collect();
        hrefs.sort();
        hrefs.dedup();
        let mut opened: Vec<String> = hrefs.iter().filter_map(|href| site(href)).collect();
        opened.sort();
        opened.dedup();
        let name = message.from.name.trim().to_string();
        let text = fold(&page.text);
        let seen = format!("{} \n {} \n {text}", fold(&name), fold(message.subject));
        Facts {
            org: org_of(&from),
            links: hrefs.len(),
            run: run(&seen),
            message,
            from,
            name,
            page,
            opened,
            seen,
            text,
        }
    }

    fn checked(&self) -> bool {
        self.message.proof != Proof::Unread
    }

    /// Proven to come from the From address's own organisation.
    fn proven(&self) -> bool {
        self.message.proof == Proof::Sender || self.message.authenticity == Authenticity::Pass
    }

    /// Checked, and the sender's own organisation isn't proven.
    fn unproven(&self) -> bool {
        self.checked() && !self.proven()
    }

    /// Whether the subject or the sender's name is about signing in, a locked account and
    /// the like.
    fn asks(&self) -> bool {
        asks(&fold(self.message.subject)) || asks(&fold(&self.name))
    }

    fn opening(&self) -> &str {
        start(&self.text, OPENING_CHARS)
    }

    /// Whether a reader sees `org` named anywhere: whole, by the words it is the initials
    /// of, or but for what a site adds to its name (`oakrentals-app.com`).
    fn names(&self, org: &str) -> bool {
        self.names_whole(org) || self.names_initials(org) || self.names_all_but_service(org)
    }

    /// "American Homes 4 Rent" for `ah4r.com`. Four letters and more: fewer turn up in any
    /// text.
    fn names_initials(&self, org: &str) -> bool {
        let short: Vec<char> = run(&fold(&label(org))).chars().collect();
        let initials: Vec<char> = self
            .seen
            .split(|c: char| !c.is_alphanumeric())
            .filter_map(|word| word.chars().next())
            .collect();
        short.len() >= 4 && initials.windows(short.len()).any(|words| words == short)
    }

    fn names_all_but_service(&self, org: &str) -> bool {
        let name = fold(&label(org));
        let (service, own): (Vec<&str>, Vec<&str>) = name
            .split('-')
            .filter(|part| !part.is_empty())
            .partition(|part| super::SERVICE_WORDS.contains(part));
        !service.is_empty()
            && !own.is_empty()
            && own
                .iter()
                .all(|part| part.chars().count() >= 5 && self.run.contains(part))
    }

    fn names_whole(&self, org: &str) -> bool {
        let name = label(org);
        let (short, whole) = (run(&fold(&name)), run(&fold(org)));
        let letters = short.chars().count();
        if letters >= 5 {
            return self.run.contains(&short);
        }
        if letters < 4 && whole.chars().count() >= 5 && self.run.contains(&whole) {
            return true;
        }
        has_word(&self.seen, &fold(&name))
    }

    /// The message never shows who sent it: a page, or a request, whose links all leave the
    /// sender's site, and neither that site nor where they go is named anywhere a reader can
    /// see. An honest sender's mail says whose it is, in its name, its text or its links.
    fn nameless(&self) -> Option<Sign> {
        let message = self.message;
        let org = self.org.as_deref().filter(|org| !is_personal(org))?;
        let opens = self
            .opened
            .iter()
            .find(|site| !SENDING_SERVICES.contains(&site.as_str()))?;
        message.html?;
        // Leaving a list takes a sender someone answers for, and so does a government's own
        // domain, unless it is shown not to be theirs.
        let answers = message.unsubscribe.is_some() && message.proof != Proof::Nothing
            || !self.unproven() && is_government(org);
        // A message passed on, or all quoted: its links are those of whoever wrote it first.
        let passed_on = crate::quoted::carries_another_message(message.blocks)
            || super::links(message).is_empty()
                && message
                    .blocks
                    .iter()
                    .any(|block| block.spans.iter().any(|span| span.link.is_some()));
        if answers
            || passed_on
            || self.links >= MANY_LINKS
            || self.goes_home(org)
            || self.shows(org)
        {
            return None;
        }
        if self.opened.iter().any(|site| self.names(site))
            || self.is_person()
            || self.answers_to_named(org)
            || self.address_names()
        {
            return None;
        }
        let page = self.is_page() || !self.page.images.is_empty();
        let asking = self.asks() || asks(start(&self.text, ASKING_CHARS)) || self.unproven();
        (page || asking && !self.name_in_address()).then(|| Sign::Nameless {
            domain: org.to_string(),
            opens: opens.clone(),
        })
    }

    /// Whether replies go to another company's own domain, which the message names: a
    /// service writing for it.
    fn answers_to_named(&self, org: &str) -> bool {
        self.message
            .reply_to
            .and_then(|person| org_of(&person.address))
            .is_some_and(|to| to != org && !is_personal(&to) && self.names(&to))
    }

    /// Without a name, the address is what a reader sees as the sender: whether what comes
    /// before its `@` says whose message this is (`oakrentals.reply@…` about Oak Rentals).
    fn address_names(&self) -> bool {
        let local = fold(self.from.split('@').next().unwrap_or_default());
        self.name.is_empty()
            && local
                .split(|c: char| !c.is_alphanumeric())
                .filter(|word| word.chars().count() >= 5 && !super::SERVICE_WORDS.contains(word))
                .any(|word| self.run.contains(word))
    }

    /// Whether a link goes to the sender's site or that of whoever signed for them.
    fn goes_home(&self, org: &str) -> bool {
        let signers = self
            .message
            .signers
            .iter()
            .map(String::as_str)
            .filter(|signer| !SENDING_SERVICES.contains(signer));
        let homes: Vec<&str> = std::iter::once(org).chain(signers).collect();
        self.opened
            .iter()
            .any(|site| homes.iter().any(|home| kin(site, home)))
    }

    /// Whether the message shows the sender's domain: named in what a reader sees, in its
    /// links or pictures, or in the sender's name, whole or as its initials.
    fn shows(&self, org: &str) -> bool {
        let short = run(&fold(&label(org)));
        let length = short.chars().count();
        let name = fold(&self.name);
        let words: Vec<&str> = name
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        let long: Vec<&str> = words
            .iter()
            .copied()
            .filter(|w| w.chars().count() >= 4 && !super::SERVICE_WORDS.contains(w))
            .collect();
        let initials: String = words.iter().filter_map(|w| w.chars().next()).collect();
        let joined: String = words.concat();
        let alike = |word: &str| {
            word.chars().count() >= 5 && length >= 5 && start(word, 4) == start(&short, 4)
        };
        self.names(org)
            || length >= 4
                && self
                    .page
                    .links
                    .iter()
                    .any(|link| run(&fold(&link.href)).contains(&short))
            || self
                .page
                .images
                .iter()
                .filter_map(|src| site(src))
                .any(|site| kin(&site, org))
            || long.iter().any(|w| short.contains(w) || w.contains(&short))
            || (2..=5).contains(&length) && initials.starts_with(&short)
            || initials.chars().count() >= 3 && short.starts_with(&initials)
            || !short.is_empty() && joined == short
            || words.iter().copied().chain([joined.as_str()]).any(alike)
    }

    /// Someone writing as themselves: a personal name that is in the address too, or one on
    /// a proven letter without a page's design.
    fn is_person(&self) -> bool {
        let words: Vec<&str> = self.name.split_whitespace().collect();
        let plain = (2..=3).contains(&words.len())
            && words.iter().all(|w| {
                let bare = w.trim_end_matches('.');
                !bare.is_empty()
                    && bare.chars().all(|c| c.is_alphabetic() || "'’-".contains(c))
                    && !super::SERVICE_WORDS.contains(&fold(bare).as_str())
            });
        if !plain {
            return false;
        }
        let folded: Vec<String> = words.iter().map(|w| run(&fold(w))).collect();
        let local = run(&fold(self.from.split('@').next().unwrap_or_default()));
        let initials: String = folded.iter().filter_map(|w| w.chars().next()).collect();
        let ends: String = [folded.first(), folded.last()]
            .into_iter()
            .flatten()
            .filter_map(|w| w.chars().next())
            .collect();
        let first = initials.chars().take(1).collect::<String>();
        let last = folded.last().map(|w| start(w, 3)).unwrap_or_default();
        let tied = !local.is_empty()
            && (folded
                .iter()
                .any(|w| w.chars().count() >= 3 && local.contains(w.as_str()))
                || local == initials
                || local == ends
                || local.starts_with(&format!("{first}{last}")));
        let capital = words.iter().all(|w| {
            w.starts_with(char::is_uppercase) && (w.len() < 2 || w.chars().any(char::is_lowercase))
        });
        let page = self.page.tables > 0 || self.page.backgrounds > 1 || self.is_page();
        tied || capital && self.proven() && !page
    }

    /// Laid out to be clicked on: a button, or a picture that is a link.
    fn is_page(&self) -> bool {
        self.page.button || self.page.links.iter().any(|link| link.pictured)
    }

    /// Part of the sender's name is in their address before the `@`.
    fn name_in_address(&self) -> bool {
        let local = run(&fold(self.from.split('@').next().unwrap_or_default()));
        let name = fold(&self.name);
        let words: Vec<&str> = name
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() >= 3)
            .collect();
        words.len() <= 4 && words.iter().any(|w| local.contains(w))
    }

    /// Thousands of letters no reader sees: there to get past a spam filter.
    fn wall(&self) -> Option<Sign> {
        (self.page.hidden >= WALL_OF_TEXT).then_some(Sign::HiddenText)
    }

    /// A From address no mail can come from. Not a device or a program on the user's own
    /// network, which writes plainly and without links.
    fn impossible(&self) -> Option<Sign> {
        let domain = self.from.rsplit('@').next().unwrap_or_default();
        let inside = domain.rsplit('.').next().is_some_and(|end| {
            [
                "local",
                "localhost",
                "localdomain",
                "lan",
                "internal",
                "intranet",
                "home",
                "corp",
                "private",
                "test",
                "example",
                "invalid",
            ]
            .contains(&end)
        }) || domain.ends_with("home.arpa");
        // Letters that only look like plain ones, as names in bold math letters: read as the
        // plain ones, no one can register them.
        let as_written = crate::mail::ascii_domain(domain).is_some_and(|ascii| {
            ascii == domain || url::quirks::domain_to_unicode(&ascii) == domain
        });
        let whole = self.org.is_some() && as_written && !self.from.contains(char::is_whitespace);
        (self.checked()
            && !self.proven()
            && !whole
            && !inside
            && (self.message.html.is_some() || !self.opened.is_empty()))
        .then(|| Sign::ImpossibleAddress {
            address: self.from.clone(),
        })
    }

    /// Letters swapped or split so that a name or subject reads one way and is another.
    fn odd_letters(&self) -> Option<Sign> {
        // One letter typed on the wrong keyboard is a slip in a subject, not in a name.
        [(self.name.as_str(), 1), (self.message.subject, 2)]
            .into_iter()
            .find(|(text, least)| odd_words(text) >= *least)
            .map(|(text, _)| text)
            .map(|text| Sign::OddLetters {
                text: text.trim().to_string(),
            })
    }

    /// The sender goes by the user's own address or company, from somewhere else.
    fn your_name(&self, senders: &Senders) -> Option<Sign> {
        if self.is_own(senders) || self.for_someone() {
            return None;
        }
        let name = fold(&self.name);
        let words: Vec<String> = name
            .split(|c: char| !c.is_alphanumeric())
            .map(str::to_string)
            .collect();
        let own = senders
            .addresses
            .iter()
            .find(|address| name.contains(address.as_str()))
            .or_else(|| {
                senders.own.iter().find(|org| {
                    let short = run(&fold(&label(org)));
                    name.contains(org.as_str())
                        || short.chars().count() >= 4 && words.contains(&short)
                })
            })?;
        let mailbox = about_mailbox(&name) || about_mailbox(&fold(self.message.subject));
        (self.asks() || mailbox || self.message.proof == Proof::Nothing)
            .then(|| Sign::YourName { name: own.clone() })
    }

    /// Word of the user's mailbox (its storage, held messages) from someone other than who
    /// runs it.
    fn mailbox_notice(&self, senders: &Senders) -> Option<Sign> {
        let elsewhere = self
            .opened
            .iter()
            .any(|site| Some(site) != self.org.as_ref());
        if self.is_own(senders)
            || !self.checked()
            || self.message.authenticity == Authenticity::Pass
            || !elsewhere && self.message.attachments.is_empty()
        {
            return None;
        }
        let opening = self.opening();
        let told = about_mailbox(&fold(self.message.subject)) || about_mailbox(&fold(&self.name));
        let named = senders.addresses.iter().any(|a| opening.contains(a));
        (told || named && about_mailbox(opening) && asks(opening)).then_some(Sign::MailboxNotice)
    }

    /// "Dear you@example.com": whoever writes knows only the address.
    fn greets_by_address(&self, senders: &Senders) -> Option<Sign> {
        let opening = self.opening();
        if !self.checked()
            || self.message.authenticity == Authenticity::Pass
            || !(self.asks() || about_mailbox(opening))
        {
            return None;
        }
        senders
            .addresses
            .iter()
            .any(|address| greeted(opening, address))
            .then_some(Sign::GreetsByAddress)
    }

    /// Nothing but a picture, from a sender that isn't proven: its words are kept from
    /// whatever reads mail.
    fn only_picture(&self) -> Option<Sign> {
        let letters = self.text.split_whitespace().map(str::len).sum::<usize>();
        let picture = !self.page.images.is_empty()
            || self
                .message
                .html
                .is_some_and(|html| html.contains("cid:") || html.contains("data:image"));
        (self.unproven() && letters < FEW_LETTERS && picture && !self.is_person())
            .then_some(Sign::OnlyPicture)
    }

    fn is_own(&self, senders: &Senders) -> bool {
        self.org
            .as_ref()
            .is_some_and(|org| senders.own.contains(org))
    }

    /// "Ana via DocuSign".
    fn for_someone(&self) -> bool {
        self.name
            .to_lowercase()
            .split_whitespace()
            .any(|w| w == "via")
    }
}

/// A message without HTML, as a page: its text and the links written in it.
fn plain(message: &Input) -> Page {
    let mut page = Page::default();
    for block in message.blocks {
        page.text.push_str(&block.text);
        page.text.push('\n');
    }
    page.links = super::links(message)
        .into_iter()
        .map(|link| super::page::PageLink {
            text: link.text,
            href: link.href,
            pictured: false,
        })
        .collect();
    page
}

/// The site an address opens: its organisational domain, or a bare number as is. None for a
/// name no site can have (`http://c/`), which a broken link or a network's own page leaves.
fn site(href: &str) -> Option<String> {
    super::host_org(href).or_else(|| {
        let url = url::Url::parse(href.trim()).ok()?;
        match url.host()? {
            url::Host::Domain(_) => None,
            number => Some(number.to_string()),
        }
    })
}

/// Letters and digits alone.
fn run(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).collect()
}

fn start(text: &str, chars: usize) -> &str {
    text.char_indices()
        .nth(chars)
        .map_or(text, |(at, _)| &text[..at])
}

fn has_word(text: &str, word: &str) -> bool {
    word.chars().count() >= 2
        && text.match_indices(word).any(|(at, _)| {
            let before = text[..at].chars().next_back();
            let after = text[at + word.len()..].chars().next();
            !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
        })
}

/// Two sites of one company, as far as their names say: one holds the other's.
fn kin(one: &str, other: &str) -> bool {
    if one == other {
        return true;
    }
    let forms = |org: &str| [run(&fold(&label(org))), run(&fold(org))];
    forms(one).iter().any(|a| {
        forms(other).iter().any(|b| {
            a.chars().count().min(b.chars().count()) >= 4
                && (a.contains(b.as_str()) || b.contains(a.as_str()))
        })
    })
}

/// Whether `text` (folded) greets by `address`: "Dear you@example.com", "Hello user you@…".
fn greeted(text: &str, address: &str) -> bool {
    const GREETINGS: &[&str] = &[
        "dear",
        "hello",
        "hi",
        "hey",
        "attn",
        "attention",
        "bonjour",
        "cher",
        "hallo",
        "estimado",
        "ola",
        "greetings",
    ];
    const FILLERS: &[&str] = &[
        "email", "e-mail", "mail", "user", "customer", "client", "account", "owner",
    ];
    text.match_indices(address).any(|(at, _)| {
        text[..at]
            .split(|c: char| c.is_whitespace() || ",:!.<(".contains(c))
            .rev()
            .filter(|w| !w.is_empty())
            .take(4)
            .find(|w| !FILLERS.contains(w))
            .is_some_and(|w| GREETINGS.contains(&w))
    })
}

/// Whether `text` (folded) is about an account's sign-in, a lock on it or its renewal, in
/// the languages scams come in most.
pub(super) fn asks(text: &str) -> bool {
    const STEMS: &[&str] = &[
        "verif",
        "validat",
        "suspen",
        "unusual",
        "suspicious",
        "unauthor",
        "password",
        "passcode",
        "deactivat",
        "reactivat",
        "restrict",
        "expir",
        "terminat",
        "declined",
        "disabled",
        "passwort",
        "gesperrt",
        "bestatig",
        "sicherheit",
        "aktualisier",
        "abgelaufen",
        "suspendu",
        "contrasen",
        "bloquead",
        "bloqueio",
        "actualiz",
        "atualiz",
        "seguridad",
        "seguranca",
        "senha",
        "cuenta",
        "compte",
        "konto",
        "wachtwoord",
        "geblokkeerd",
        "beveilig",
        "verloopt",
        "scaden",
        "sospes",
        "haslo",
        "zablokow",
        "weryfik",
        "login",
        "logon",
        "signin",
    ];
    const PHRASES: &[&str] = &[
        "confirm your",
        "confirm that",
        "confirm the",
        "locked",
        "lockout",
        "limited",
        "sign in",
        "sign-in",
        "log in",
        "log-in",
        "de-activat",
        "re-activat",
        "security alert",
        "security notice",
        "security warning",
        "security update",
        "update your",
        "upgrade your",
        "action required",
        "action needed",
        "on hold",
        "failed payment",
        "payment failed",
        "payment declined",
        "payment issue",
        "payment problem",
        "billing problem",
        "billing issue",
        "account notice",
        "account alert",
        "account update",
        "account statement",
        "account review",
        "final notice",
        "final warning",
        "wallet",
        "mot de passe",
    ];
    PHRASES.iter().any(|phrase| text.contains(phrase))
        || text
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| STEMS.iter().any(|stem| word.contains(stem)))
}

/// Whether `text` (folded) is about a mailbox and who runs it.
fn about_mailbox(text: &str) -> bool {
    const PHRASES: &[&str] = &[
        "mailbox",
        "mail box",
        "webmail",
        "web mail",
        "email account",
        "e-mail account",
        "mail account",
        "email storage",
        "mail storage",
        "email quota",
        "mail quota",
        "email admin",
        "mail admin",
        "email server",
        "mail server",
        "email service",
        "mail service",
        "email migration",
        "mail migration",
        "email deactivat",
        "mail deactivat",
        "email password",
        "mail password",
        "email upgrade",
        "mail upgrade",
        "incoming mail",
        "incoming message",
        "incoming email",
        "pending mail",
        "pending message",
        "pending email",
        "undelivered mail",
        "undelivered message",
        "undelivered email",
        "quarantined mail",
        "quarantined message",
        "quarantined email",
        "held message",
        "held mail",
        "held email",
        "blocked message",
        "blocked mail",
        "blocked email",
        "storage limit",
        "storage quota",
        "storage full",
        "storage almost",
        "storage exceed",
        "quota",
        "helpdesk",
        "help desk",
        "it support",
        "it desk",
        "it department",
        "it service",
        "it security",
        "postmaster",
        "system admin",
        "outlook web",
        "skrzynk",
        "postfach",
        "boite mail",
        "boite aux lettres",
        "boite de reception",
        "buzon",
        "caixa de entrada",
        "caixa de correio",
        "messagerie",
    ];
    PHRASES.iter().any(|phrase| {
        text.match_indices(phrase).any(|(at, _)| {
            // "it support", not "submit support".
            !text[..at]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric)
        })
    })
}

/// How many times text hides what it says: invisible characters or struck-through letters
/// inside a word (each counts as two: no keyboard slips into those), or a word of Latin
/// letters and look-alikes from another script. A name that joins two scripts as they are
/// (`ГЛАВCLUB`) hides nothing.
fn odd_words(text: &str) -> usize {
    use icu_properties::{CodePointMapData, props::Script};
    let script = CodePointMapData::<Script>::new();
    let latin = |c: char| script.get(c) == Script::Latin;
    let unseen = |c: char| {
        matches!(c,
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
            | '\u{034f}' | '\u{115f}' | '\u{1160}' | '\u{3164}' | '\u{feff}'
            | '\u{fe00}'..='\u{fe0e}' | '\u{e0000}'..='\u{e01ef}')
    };
    let chars: Vec<char> = text.chars().filter(|c| *c != '\u{ad}').collect();
    let mut last: Option<char> = None;
    let mut between = false;
    for &c in &chars {
        if unseen(c) {
            between = true;
            continue;
        }
        if between && latin(c) && last.is_some_and(latin) {
            return 2;
        }
        between = false;
        last = Some(c);
    }
    let struck = |c: char| matches!(c, '\u{334}'..='\u{338}' | '\u{700}'..='\u{74a}');
    if chars
        .windows(2)
        .any(|pair| pair[0].is_ascii_alphabetic() && struck(pair[1]))
    {
        return 2;
    }
    chars
        .split(|c| !c.is_alphabetic())
        .filter(|word| word.len() >= 3)
        .filter(|word| {
            let mut others = word.iter().filter(|c| !latin(**c)).peekable();
            word.iter().any(|c| latin(*c))
                && others.peek().is_some()
                && others.all(|c| {
                    let like = super::skeleton(&c.to_string());
                    !like.is_empty() && like.is_ascii()
                })
        })
        .count()
}
