use std::collections::BTreeMap;

use chrono::{NaiveDate, TimeZone as _};

use super::*;
use crate::calendar::repeat::{Ends, On, Repeat};
use crate::fetching::serve::{Asked as Request, Reply, Server};

const HOST: &str = "dav.example.com";

/// A CalDAV server in memory: files by their path, and how often each was written.
#[derive(Default)]
struct Kept {
    calendars: BTreeMap<String, String>,
    files: BTreeMap<String, (u32, String)>,
    sends: bool,
    /// The next change is made, and its answer lost.
    loses: bool,
    /// What moving is refused with.
    stays: Option<u16>,
}

type Shared = Arc<Mutex<Kept>>;

fn many(responses: String) -> Reply {
    let mut reply = Reply::ok(format!(
        "<d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"{CALDAV}\" xmlns:a=\"{APPLE}\">\
         {responses}</d:multistatus>"
    ));
    reply.status = 207;
    reply
}

fn one(href: &str, props: &str) -> String {
    format!(
        "<d:response><d:href>{href}</d:href><d:propstat><d:prop>{props}</d:prop>\
         <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
    )
}

impl Kept {
    fn answer(&mut self, asked: &Request) -> Reply {
        let body = String::from_utf8_lossy(&asked.body).into_owned();
        let path = asked.path.clone();
        let is_calendar = |path: &str| self.calendars.contains_key(path);
        let version = |path: &str| {
            self.files
                .get(path)
                .map(|(version, _)| format!("\"{version}\""))
        };
        let is_refused = asked
            .header("if-match")
            .is_some_and(|tag| version(&path).as_deref() != Some(tag))
            || (asked.header("if-none-match") == Some("*") && self.files.contains_key(&path));
        let data = |path: &String, (version, text): &(u32, String)| {
            one(
                path,
                &format!(
                    "<d:getetag>\"{version}\"</d:getetag><c:calendar-data>{}</c:calendar-data>",
                    xml_lines(text)
                ),
            )
        };
        match asked.method.as_str() {
            "OPTIONS" => {
                let mut reply = Reply::ok("");
                let sends = if self.sends {
                    ", calendar-auto-schedule"
                } else {
                    ""
                };
                reply
                    .headers
                    .push(("DAV".into(), format!("1, 3, calendar-access{sends}")));
                reply
            }
            "PROPFIND" if path == "/principals/ana/" => many(one(
                &path,
                "<c:calendar-home-set><d:href>/cal/ana/</d:href></c:calendar-home-set>\
                 <c:calendar-user-address-set><d:href>mailto:ana@example.com</d:href>\
                 <d:href>/principals/ana/</d:href></c:calendar-user-address-set>\
                 <c:schedule-outbox-URL><d:href>/cal/ana/outbox/</d:href></c:schedule-outbox-URL>",
            )),
            "PROPFIND" => many(
                self.calendars
                    .iter()
                    .map(|(path, name)| {
                        one(
                            path,
                            &format!(
                                "<d:resourcetype><d:collection/><c:calendar/></d:resourcetype>\
                             <d:displayname>{name}</d:displayname>\
                             <a:calendar-color>#FF2968FF</a:calendar-color>"
                            ),
                        )
                    })
                    .chain([one(
                        "/cal/ana/",
                        "<d:resourcetype><d:collection/></d:resourcetype>",
                    )])
                    .collect(),
            ),
            "REPORT" if body.contains("calendar-multiget") => many(
                self.files
                    .iter()
                    .filter(|(path, _)| body.contains(&format!("<d:href>{path}</d:href>")))
                    .map(|(path, file)| data(path, file))
                    .collect(),
            ),
            "REPORT" => many(
                self.files
                    .iter()
                    .filter(|(file, _)| file.starts_with(&path))
                    .map(|(path, file)| data(path, file))
                    .collect(),
            ),
            _ if is_refused => Reply::status(412),
            "MKCALENDAR" => {
                let name = body.split("<d:displayname>").nth(1).unwrap_or_default();
                let name = name.split('<').next().unwrap_or_default().to_string();
                self.calendars.insert(path, name);
                self.done(201)
            }
            "PUT" => {
                let next = self.files.get(&path).map_or(1, |(version, _)| version + 1);
                self.files.insert(path, (next, body));
                self.done(201)
            }
            "DELETE" if is_calendar(&path) => {
                self.calendars.remove(&path);
                self.done(204)
            }
            "DELETE" => match self.files.remove(&path) {
                Some(_) => self.done(204),
                None => Reply::status(404),
            },
            "MOVE" if self.stays.is_some() => Reply::status(self.stays.unwrap()),
            "MOVE" => {
                let to = asked.header("destination").unwrap_or_default();
                let to = to
                    .strip_prefix("https://dav.example.com")
                    .unwrap()
                    .to_string();
                let file = self.files.remove(&path).unwrap();
                self.files.insert(to, file);
                self.done(201)
            }
            _ => Reply::status(405),
        }
    }

    fn done(&mut self, status: u16) -> Reply {
        match std::mem::take(&mut self.loses) {
            true => Reply::status(502),
            false => Reply::status(status),
        }
    }
}

fn xml_lines(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('\r', "&#13;")
}

fn server(sends: bool) -> (Server, Shared) {
    let kept: Shared = Default::default();
    {
        let mut kept = kept.lock().unwrap();
        kept.sends = sends;
        kept.calendars
            .insert("/cal/ana/work/".into(), "Work".into());
        kept.calendars
            .insert("/cal/ana/home/".into(), "Home".into());
    }
    let server = Server::start(&[HOST]);
    let answering = kept.clone();
    server.handle(move |asked| Some(answering.lock().unwrap().answer(asked)));
    (server, kept)
}

fn account() -> Account {
    Account {
        id: "abc123".into(),
        service: Service::CalDav,
        email: "ana@example.com".into(),
        identity: None,
        region: None,
        server: Some(format!("https://{HOST}/principals/ana/")),
    }
}

fn provider() -> CalDav {
    let home = url::Url::parse(&format!("https://{HOST}/principals/ana/")).unwrap();
    CalDav::new(&account(), Dav::new("abc123", home, "ana", "secret"))
}

const WORK: &str = "/cal/ana/work/";

/// 9:00 on `day` of January 2027 in Paris, wherever this runs.
fn at(day: u32, hour: u32) -> When {
    let paris = chrono_tz::Europe::Paris;
    When::At(
        paris
            .with_ymd_and_hms(2027, 1, day, hour, 0, 0)
            .unwrap()
            .to_utc(),
    )
}

fn january() -> (DateTime<Utc>, DateTime<Utc>) {
    let start = |month| Utc.with_ymd_and_hms(2027, month, 1, 0, 0, 0).unwrap();
    (start(1), start(2))
}

fn draft(title: &str, day: u32) -> Draft {
    Draft {
        key: Draft::new_key(),
        title: title.into(),
        start: at(day, 9),
        end: at(day, 10),
        place: "Room 4; upstairs, left".into(),
        notes: "First line\nSecond line, with a \\".into(),
        guests: Vec::new(),
        repeat: None,
        was: None,
        reminder: Some(15),
        color: None,
        free: false,
        marked_private: false,
        video: false,
        agreed: 0,
    }
}

fn weekly(title: &str, times: u32) -> Draft {
    let mut repeat = Repeat::new(1, On::Weeks([0].into()));
    repeat.ends = Ends::After(times);
    Draft {
        repeat: Some(repeat),
        ..draft(title, 4)
    }
}

/// The titles of `calendar` in January, each with its day and hour.
fn shown(provider: &CalDav, calendar: &str) -> Vec<String> {
    let (from, to) = january();
    let mut events = provider.events(calendar, from, to).unwrap();
    events.sort_by_key(|event| event.start.moment());
    let show = |event: &Event| match event.start {
        When::At(at) => {
            let at = at.with_timezone(&chrono_tz::Europe::Paris);
            format!("{} {}", event.title, at.format("%d %H"))
        }
        When::Day(day) => format!("{} {}", event.title, day.format("%d")),
    };
    events.iter().map(show).collect()
}

fn on(provider: &CalDav, calendar: &str, day: u32) -> Event {
    let (from, to) = january();
    let events = provider.events(calendar, from, to).unwrap();
    let is_there = |event: &Event| match event.start {
        When::At(at) => {
            at.with_timezone(&chrono_tz::Europe::Paris)
                .format("%d")
                .to_string()
                == format!("{day:02}")
        }
        When::Day(at) => at == NaiveDate::from_ymd_opt(2027, 1, day).unwrap(),
    };
    events
        .into_iter()
        .find(is_there)
        .expect("an event that day")
}

/// Everything a user does with one calendar, on any server: the one in memory, and real ones
/// (`a_real_server_keeps_all_of_it`).
fn a_day_of_use(provider: &CalDav) {
    let calendar = provider.create_calendar("Nimbra & co").unwrap();
    assert_eq!(calendar.name, "Nimbra & co");
    assert!(calendar.writable && calendar.own && calendar.deletable);
    let id = calendar.id.as_str();
    let other = provider.create_calendar("Other").unwrap().id;

    // Once.
    let asked = draft("Réunion, à 9 h", 12);
    let made = provider.create(id, &asked).unwrap();
    assert_eq!(
        (made.title.as_str(), made.start, made.end),
        (asked.title.as_str(), asked.start, asked.end)
    );
    assert_eq!(
        (&made.place, &made.notes, made.reminder),
        (&asked.place, &asked.notes, Some(15))
    );
    assert!(made.mine && made.series.is_none() && !made.free);
    let moved = Draft {
        start: at(13, 14),
        end: at(13, 15),
        free: true,
        marked_private: true,
        reminder: None,
        ..Draft::of(&made)
    };
    let made = provider.update(&made, &moved, Times::This).unwrap();
    assert_eq!(
        (made.start, made.free, made.marked_private, made.reminder),
        (at(13, 14), true, true, None)
    );
    assert_eq!(on(provider, id, 13), made);
    // The same change, from what the user saw before.
    let stale = Event {
        title: "Before".into(),
        ..made.clone()
    };
    let late = Draft {
        title: "After".into(),
        ..Draft::of(&stale)
    };
    let refused = provider.update(&stale, &late, Times::This).unwrap_err();
    assert!(refused.is::<super::super::Changed>());
    // A whole day.
    let day = |day| When::Day(NaiveDate::from_ymd_opt(2027, 1, day).unwrap());
    let whole = Draft {
        start: day(20),
        end: day(22),
        ..Draft::of(&made)
    };
    let made = provider.update(&made, &whole, Times::This).unwrap();
    assert_eq!((made.start, made.end), (day(20), day(22)));
    // To another calendar and back.
    assert_eq!(provider.ways(&made).unwrap().moved, None);
    let there = provider.move_to(&made, &other).unwrap();
    assert_eq!(
        (there.calendar.as_str(), there.start),
        (other.as_str(), day(20))
    );
    assert!(shown(provider, id).is_empty());
    let made = provider.move_to(&there, id).unwrap();
    provider.delete(&made, Times::This).unwrap();
    provider.delete(&made, Times::This).unwrap();
    assert!(shown(provider, id).is_empty());

    // Again and again.
    let first = provider.create(id, &weekly("Team", 4)).unwrap();
    assert_eq!(first.start, at(4, 9));
    assert_eq!(
        shown(provider, id),
        ["Team 04 09", "Team 11 09", "Team 18 09", "Team 25 09"]
    );
    let one = on(provider, id, 11);
    let later = Draft {
        title: "Team, late".into(),
        start: at(12, 11),
        end: at(12, 12),
        ..Draft::of(&one)
    };
    let one = provider.update(&one, &later, Times::This).unwrap();
    assert_eq!((one.start, one.original), (at(12, 11), Some(at(11, 9))));
    provider.delete(&on(provider, id, 18), Times::This).unwrap();
    assert_eq!(
        shown(provider, id),
        ["Team 04 09", "Team, late 12 11", "Team 25 09"]
    );
    let last = on(provider, id, 25);
    assert_eq!(
        provider.changed_alone(&last).unwrap(),
        Some(vec![at(11, 9), at(18, 9)])
    );
    // Another place for all: what is one's own stays.
    let place = Draft {
        place: "Room 5".into(),
        ..Draft::of(&last)
    };
    let last = provider.update(&last, &place, Times::All).unwrap();
    assert_eq!(
        shown(provider, id),
        ["Team 04 09", "Team, late 12 11", "Team 25 09"]
    );
    assert_eq!(on(provider, id, 12).place, "Room 5");
    // Another hour for all: the user hears first of what is lost.
    let hour = Draft {
        start: at(25, 16),
        end: at(25, 17),
        ..Draft::of(&last)
    };
    let lost = provider.update(&last, &hour, Times::All).unwrap_err();
    assert_eq!(
        lost.downcast::<series::Loses>().unwrap(),
        series::Loses(Some(2))
    );
    let hour = Draft { agreed: 2, ..hour };
    provider.update(&last, &hour, Times::All).unwrap();
    assert_eq!(
        shown(provider, id),
        ["Team 04 16", "Team 11 16", "Team 18 16", "Team 25 16"]
    );
    // From one of them on.
    let third = on(provider, id, 18);
    let new = Draft {
        title: "New team".into(),
        start: at(19, 10),
        end: at(19, 11),
        ..Draft::of(&third)
    };
    let new = provider.update(&third, &new, Times::Following).unwrap();
    assert_ne!(new.series, third.series);
    let both = [
        "Team 04 16",
        "Team 11 16",
        "New team 19 10",
        "New team 26 10",
    ];
    assert_eq!(shown(provider, id), both);
    // How it repeats.
    let was = provider.repeats(&new).unwrap();
    let Repeats::Series(series) = &was else {
        panic!("a series")
    };
    assert_eq!(series.repeat.as_ref().unwrap().ends, Ends::After(2));
    let daily = Draft {
        repeat: Some(Repeat {
            ends: Ends::After(3),
            ..Repeat::new(1, On::Days)
        }),
        was: Some(was),
        ..Draft::of(&new)
    };
    provider.update(&new, &daily, Times::All).unwrap();
    let days = ["New team 19 10", "New team 20 10", "New team 21 10"];
    assert_eq!(shown(provider, id)[2..], days);
    provider
        .delete(&on(provider, id, 20), Times::Following)
        .unwrap();
    assert_eq!(shown(provider, id)[2..], days[..1]);
    // The whole series, moved then deleted.
    let there = provider.move_to(&on(provider, id, 11), &other).unwrap();
    assert_eq!(shown(provider, &other), ["Team 04 16", "Team 11 16"]);
    provider.delete(&there, Times::All).unwrap();
    assert!(shown(provider, &other).is_empty());
    // One that is there once repeats from now on.
    let once = provider.create(&other, &draft("Lunch", 5)).unwrap();
    let again = Draft {
        repeat: weekly("", 2).repeat.map(|repeat| Repeat {
            on: On::Weeks([1].into()),
            ..repeat
        }),
        was: Some(provider.repeats(&once).unwrap()),
        ..Draft::of(&once)
    };
    provider.update(&once, &again, Times::This).unwrap();
    assert_eq!(shown(provider, &other), ["Lunch 05 09", "Lunch 12 09"]);

    // Found by its words.
    let words = super::super::search::Words::new("lunch room").unwrap();
    let asked = Asked {
        words: &words,
        now: january().0,
        wanted: &|| true,
    };
    let found = provider.search(&other, &asked).unwrap();
    assert_eq!(found.events.len(), 1);
    assert_eq!(found.events[0].start, at(5, 9));

    for calendar in [id, other.as_str()] {
        provider.delete_calendar(calendar).unwrap();
    }
    let left = provider.calendars().unwrap();
    assert!(
        !left
            .iter()
            .any(|calendar| calendar.id == id || calendar.id == other)
    );
}

#[test]
fn a_calendar_is_used_all_day() {
    let (_server, _) = server(false);
    a_day_of_use(&provider());
}

/// Against a server that runs here, over plain HTTP on this port, in a test alone:
/// `NIMBRA_CALDAV=8080,ana,secret cargo test real_server -- --ignored`. After these, a path,
/// then the address and the password of `leo`, a second user to invite.
#[test]
#[ignore = "needs a server"]
fn a_real_server_keeps_all_of_it() {
    let said = std::env::var("NIMBRA_CALDAV").expect("port,user,password[,path]");
    let said: Vec<&str> = said.split(',').collect();
    let port = said[0].parse().unwrap();
    crate::fetching::route("localhost", port);
    let path = said.get(3).unwrap_or(&"");
    let asked = SignInAsked {
        user: said[1].into(),
        password: said[2].into(),
        server: format!("https://localhost{path}"),
    };
    let connected = connect(&asked).unwrap();
    println!("signed in at {}", connected.principal);
    let dav = Dav::new("abc123", connected.principal.clone(), said[1], said[2]);
    let provider = CalDav::new(&account_of(said[1]), dav);
    for calendar in provider.calendars().unwrap() {
        println!("{calendar:?}");
    }
    a_day_of_use(&provider);
    if let [email, password] = said[4.min(said.len())..] {
        an_invitation(&provider, email, |path| {
            let asked = SignInAsked {
                user: "leo".into(),
                password: password.into(),
                server: format!("https://localhost{path}"),
            };
            let connected = connect(&asked).unwrap();
            let dav = Dav::new("abc123", connected.principal, "leo", password);
            CalDav::new(&account_of("leo"), dav)
        });
    }
}

/// Someone invites `email`, who answers with what `signed_in` gives.
fn an_invitation(provider: &CalDav, email: &str, signed_in: impl Fn(&str) -> CalDav) {
    let said = std::env::var("NIMBRA_CALDAV").unwrap();
    let theirs = signed_in(said.split(',').nth(3).unwrap_or_default());
    let usual = |provider: &CalDav| {
        let calendars = provider.calendars().unwrap();
        calendars.into_iter().find(|one| one.primary).unwrap()
    };
    let (own, their) = (usual(provider), usual(&theirs));
    assert!(own.invites && their.answers);
    // What a run that failed left.
    let clear = |provider: &CalDav, calendar: &str| {
        let (from, to) = january();
        for event in provider.events(calendar, from, to).unwrap() {
            provider.delete(&event, Times::All).unwrap();
        }
    };
    clear(provider, &own.id);
    clear(&theirs, &their.id);
    let guest = Guest {
        email: email.into(),
        ..Guest::default()
    };
    let meeting = Draft {
        guests: vec![guest],
        ..weekly("Invited", 3)
    };
    let made = provider.create(&own.id, &meeting).unwrap();
    assert!(made.mine && made.guests.len() == 1);
    let asked = on(&theirs, &their.id, 11);
    assert_eq!((asked.mine, asked.answer), (false, Some(Answer::Waiting)));
    theirs.answer(&asked, Answer::Yes, Times::All).unwrap();
    theirs
        .answer(&on(&theirs, &their.id, 18), Answer::No, Times::This)
        .unwrap();
    let answers = |day| on(provider, &own.id, day).guests[0].answer;
    assert_eq!((answers(11), answers(18)), (Answer::Yes, Answer::No));
    let (from, to) = january();
    let busy = provider.busy(&[email.to_string()], from, to).unwrap();
    println!("busy: {busy:?}");
    // Baïkal does not say, and Nextcloud counts the one refused.
    assert!(match &busy[0] {
        Seen::Busy(times) => times.len() >= 2,
        seen => *seen == Seen::Hidden,
    });
    provider
        .delete(&on(provider, &own.id, 11), Times::All)
        .unwrap();
    assert!(shown(provider, &own.id).is_empty());
    clear(&theirs, &their.id);
}

fn account_of(user: &str) -> Account {
    Account {
        email: user.into(),
        ..account()
    }
}

#[test]
fn calendars_are_read_with_what_can_be_done_in_them() {
    let (_server, _) = server(true);
    let calendars = provider().calendars().unwrap();
    let names: Vec<&str> = calendars
        .iter()
        .map(|calendar| calendar.name.as_str())
        .collect();
    assert_eq!(names, ["Home", "Work"]);
    let home = &calendars[0];
    assert_eq!(home.color, Some(0xff2968));
    // Nothing says which one new events go to: it is chosen here, and each can be deleted.
    assert!(home.primary && home.deletable && !calendars[1].primary);
    assert!(home.invites && home.answers && !home.video);
}

fn leo() -> Guest {
    Guest {
        email: "leo@example.org".into(),
        name: "Leo; K".into(),
        ..Guest::default()
    }
}

#[test]
fn guests_are_invited_only_where_the_server_writes_to_them() {
    let meeting = Draft {
        guests: vec![leo()],
        ..draft("Pricing", 7)
    };
    {
        let (_server, kept) = server(false);
        let refused = provider().create(WORK, &meeting).unwrap_err();
        assert!(refused.is::<NotAllowed>());
        assert!(kept.lock().unwrap().files.is_empty());
    }
    let (_server, kept) = server(true);
    let provider = provider();
    let made = provider.create(WORK, &meeting).unwrap();
    assert_eq!(made.guests, [leo()]);
    assert!(made.mine);
    let text = || {
        kept.lock()
            .unwrap()
            .files
            .values()
            .next()
            .unwrap()
            .1
            .replace("\r\n ", "")
    };
    assert!(text().contains("ORGANIZER:mailto:ana@example.com"));
    assert!(text().contains("PARTSTAT=ACCEPTED:mailto:ana@example.com"));
    // They said yes, and the meeting moves: they are asked again.
    {
        let mut kept = kept.lock().unwrap();
        let file = kept.files.values_mut().next().unwrap();
        file.1 = file.1.replace("NEEDS-ACTION", "ACCEPTED");
    }
    let seen = on(&provider, WORK, 7);
    assert_eq!(seen.guests[0].answer, Answer::Yes);
    let title = Draft {
        title: "Prices".into(),
        ..Draft::of(&seen)
    };
    let seen = provider.update(&seen, &title, Times::This).unwrap();
    assert_eq!(seen.guests[0].answer, Answer::Yes);
    let later = Draft {
        start: at(7, 11),
        end: at(7, 12),
        ..Draft::of(&seen)
    };
    let seen = provider.update(&seen, &later, Times::This).unwrap();
    assert_eq!(seen.guests[0].answer, Answer::Waiting);
    assert!(text().contains("SEQUENCE:2"));
    // A reminder is nobody else's.
    let remind = Draft {
        reminder: Some(5),
        ..Draft::of(&seen)
    };
    provider.update(&seen, &remind, Times::This).unwrap();
    assert!(text().contains("SEQUENCE:2"));
}

const INVITED: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:theirs\r\n\
    DTSTAMP:20261201T000000Z\r\nDTSTART:20270108T090000Z\r\nDTEND:20270108T100000Z\r\n\
    SUMMARY:Budget\r\nORGANIZER;CN=Leo:mailto:leo@example.org\r\n\
    ATTENDEE;PARTSTAT=ACCEPTED:mailto:leo@example.org\r\n\
    ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:MAILTO:Ana@example.com\r\n\
    ATTENDEE;CUTYPE=ROOM:mailto:room@example.org\r\nX-KEPT;A=\"b;c\":yes\r\n\
    END:VEVENT\r\nEND:VCALENDAR\r\n";

fn keep(kept: &Shared, text: &str) {
    let file = (1, text.to_string());
    kept.lock()
        .unwrap()
        .files
        .insert(format!("{WORK}theirs.ics"), file);
}

#[test]
fn an_invitation_is_answered_and_nothing_else_of_it_changes() {
    let (_server, kept) = server(true);
    keep(&kept, INVITED);
    let provider = provider();
    let asked = on(&provider, WORK, 8);
    assert_eq!(
        (asked.mine, asked.can_change, asked.answer),
        (false, false, Some(Answer::Waiting))
    );
    assert_eq!(asked.guests.len(), 1);
    provider.answer(&asked, Answer::Maybe, Times::This).unwrap();
    let asked = on(&provider, WORK, 8);
    assert_eq!(asked.answer, Some(Answer::Maybe));
    let text = kept
        .lock()
        .unwrap()
        .files
        .values()
        .next()
        .unwrap()
        .1
        .clone();
    assert!(text.contains("X-KEPT;A=\"b;c\":yes") && text.contains("CUTYPE=ROOM"));
    assert!(!text.contains("SEQUENCE"));
    // It is theirs to change, but for one's own reminder.
    let title = Draft {
        title: "Mine".into(),
        ..Draft::of(&asked)
    };
    assert!(
        provider
            .update(&asked, &title, Times::This)
            .unwrap_err()
            .is::<NotAllowed>()
    );
    let remind = Draft {
        reminder: Some(30),
        ..Draft::of(&asked)
    };
    assert_eq!(
        provider
            .update(&asked, &remind, Times::This)
            .unwrap()
            .reminder,
        Some(30)
    );
}

#[test]
fn a_change_whose_answer_got_lost_is_made_once() {
    let (_server, kept) = server(true);
    let provider = provider();
    kept.lock().unwrap().loses = true;
    let made = provider.create(WORK, &draft("Once", 7)).unwrap();
    assert_eq!(shown(&provider, WORK), ["Once 07 09"]);
    kept.lock().unwrap().loses = true;
    let title = Draft {
        title: "Twice".into(),
        ..Draft::of(&made)
    };
    let made = provider.update(&made, &title, Times::This).unwrap();
    assert_eq!(made.title, "Twice");
    assert_eq!(kept.lock().unwrap().files.values().next().unwrap().0, 2);
    kept.lock().unwrap().loses = true;
    provider.delete(&made, Times::This).unwrap();
    assert!(kept.lock().unwrap().files.is_empty());
}

#[test]
fn a_server_that_does_not_move_is_given_the_file() {
    // The second is what one says that knows itself by another name.
    for refused in [405, 502] {
        let (_server, kept) = server(false);
        kept.lock().unwrap().stays = Some(refused);
        let provider = provider();
        let made = provider.create(WORK, &weekly("Team", 3)).unwrap();
        provider.move_to(&made, "/cal/ana/home/").unwrap();
        assert!(shown(&provider, WORK).is_empty());
        assert_eq!(shown(&provider, "/cal/ana/home/").len(), 3);
    }
}

#[test]
fn a_file_with_something_strange_does_not_hide_the_others() {
    let (_server, kept) = server(false);
    let provider = provider();
    provider.create(WORK, &draft("Seen", 7)).unwrap();
    keep(
        &kept,
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\nEND:VCALENDAR",
    );
    assert_eq!(shown(&provider, WORK), ["Seen 07 09"]);
    // A task, or an event without a start.
    keep(
        &kept,
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
    );
    assert_eq!(shown(&provider, WORK), ["Seen 07 09"]);
}

#[test]
fn a_time_invited_to_alone_is_one_event() {
    let (_server, kept) = server(true);
    keep(
        &kept,
        &INVITED.replace("SUMMARY", "RECURRENCE-ID:20270108T090000Z\r\nSUMMARY"),
    );
    let provider = provider();
    let asked = on(&provider, WORK, 8);
    assert_eq!(asked.series, None);
    provider.answer(&asked, Answer::Yes, Times::This).unwrap();
    assert_eq!(on(&provider, WORK, 8).answer, Some(Answer::Yes));
    provider
        .delete(&on(&provider, WORK, 8), Times::This)
        .unwrap();
    assert!(kept.lock().unwrap().files.is_empty());
}

#[test]
fn notes_with_another_look_are_not_written_over() {
    let (_server, kept) = server(false);
    let mine = INVITED.replace(
        "ORGANIZER;CN=Leo:mailto:leo@example.org\r\n",
        "X-ALT-DESC;FMTTYPE=text/html:<b>Hi</b>\r\nDESCRIPTION:Hi\r\n",
    );
    keep(&kept, &mine);
    let provider = provider();
    let event = on(&provider, WORK, 8);
    assert!(!provider.notes_are_text(&event).unwrap());
    let notes = Draft {
        notes: "Other".into(),
        ..Draft::of(&event)
    };
    assert!(
        provider
            .update(&event, &notes, Times::This)
            .unwrap_err()
            .is::<NotAllowed>()
    );
}

#[test]
fn a_reminder_is_the_last_one_before_the_event() {
    let alarm =
        |trigger: &str| format!("BEGIN:VALARM\r\nACTION:DISPLAY\r\n{trigger}\r\nEND:VALARM\r\n");
    let text = |alarms: &str| INVITED.replace("END:VEVENT", &format!("{alarms}END:VEVENT"));
    let (_server, kept) = server(false);
    let provider = provider();
    for (triggers, shown) in [
        (vec!["TRIGGER:-PT1H", "TRIGGER:-PT10M"], Some(10)),
        (vec!["TRIGGER;VALUE=DATE-TIME:20270108T083000Z"], Some(30)),
        (vec!["TRIGGER:PT5M", "TRIGGER;RELATED=END:-PT5M"], None),
        (vec!["TRIGGER:P0D"], Some(0)),
    ] {
        let alarms: String = triggers.iter().map(|trigger| alarm(trigger)).collect();
        keep(&kept, &text(&alarms));
        assert_eq!(on(&provider, WORK, 8).reminder, shown, "{triggers:?}");
    }
}

#[test]
fn an_email_that_reminds_stays_one_at_another_time() {
    let alarms = "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\n\
        BEGIN:VALARM\r\nACTION:EMAIL\r\nTRIGGER:-PT5M\r\nATTENDEE:mailto:me@example.org\r\n\
        ACKNOWLEDGED:20270101T000000Z\r\nEND:VALARM\r\n";
    let (_server, kept) = server(false);
    let provider = provider();
    // Of the user's own: nobody else's meeting.
    let mine = INVITED.replace("ORGANIZER;CN=Leo:mailto:leo@example.org\r\n", "");
    keep(
        &kept,
        &mine.replace("END:VEVENT", &format!("{alarms}END:VEVENT")),
    );
    let event = on(&provider, WORK, 8);
    assert_eq!(event.reminder, Some(5));
    let draft = Draft {
        reminder: Some(15),
        ..Draft::of(&event)
    };
    let changed = provider.update(&event, &draft, Times::This).unwrap();
    assert_eq!(changed.reminder, Some(10), "the other is the last one now");
    let kept = kept.lock().unwrap();
    let file = format!("{:?}", kept.files);
    for there in [
        "ACTION:EMAIL",
        "TRIGGER:-PT15M",
        "ACTION:DISPLAY",
        "TRIGGER:-PT10M",
        "ATTENDEE:mailto:me@",
    ] {
        assert!(file.contains(there), "{there} in {file}");
    }
    assert!(
        !file.contains("ACKNOWLEDGED") && !file.contains("TRIGGER:-PT5M"),
        "{file}"
    );
}

#[test]
fn busy_people_are_known_where_the_server_can_say() {
    let answer = "<c:schedule-response xmlns:c=\"urn:ietf:params:xml:ns:caldav\" xmlns:d=\"DAV:\">\
        <c:response><c:recipient><d:href>mailto:leo@example.org</d:href></c:recipient>\
        <c:request-status>2.0;Success</c:request-status><c:calendar-data>BEGIN:VCALENDAR\n\
        BEGIN:VFREEBUSY\nFREEBUSY;FBTYPE=BUSY:20270108T090000Z/PT1H,20270109T090000Z/20270109T093000Z\n\
        FREEBUSY;FBTYPE=FREE:20270110T090000Z/PT1H\nEND:VFREEBUSY\nEND:VCALENDAR</c:calendar-data>\
        </c:response><c:response><c:recipient><d:href>mailto:mia@example.org</d:href></c:recipient>\
        <c:request-status>3.7;Invalid calendar user</c:request-status></c:response></c:schedule-response>";
    let (server, kept) = server(true);
    server.handle(move |asked| {
        Some(match asked.method.as_str() {
            "POST" => Reply::ok(answer),
            _ => kept.lock().unwrap().answer(asked),
        })
    });
    let people = ["Leo@example.org", "mia@example.org", "zoe@example.org"].map(String::from);
    let (from, to) = january();
    let seen = provider().busy(&people, from, to).unwrap();
    let moment = |text: &str| text.parse::<DateTime<Utc>>().unwrap();
    let busy = vec![
        (
            moment("2027-01-08T09:00:00Z"),
            moment("2027-01-08T10:00:00Z"),
        ),
        (
            moment("2027-01-09T09:00:00Z"),
            moment("2027-01-09T09:30:00Z"),
        ),
    ];
    assert_eq!(seen, [Seen::Busy(busy), Seen::Hidden, Seen::Unread]);
}
