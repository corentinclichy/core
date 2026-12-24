//! Google Calendar (API v3), with `calendar.events` and `calendar.calendarlist.readonly`.

use anyhow::{Result, anyhow};
use chrono::{DateTime, Local, NaiveDate, SecondsFormat, Utc};
use serde_json::{Value, json};

use super::api::{Api, MAX_PAGES, segment, text};
use super::{Answer, Calendar, Changes, Draft, Event, Guest, Provider, Repeat, Times, When};
use super::{Gone, MOST_GUESTS, MOST_IN_A_LINE, MOST_NOTES, NotAllowed, Unsure};
use super::{color, deleted, join_in, knows_who_loses, line, link, same_address, short};
use super::{stretch, twice, zone};

pub(super) struct Google(pub Api);

/// How the id of a calendar made besides someone's own ends. Their own has their address.
const MADE: &str = "@group.calendar.google.com";

impl Google {
    fn event_path(calendar: &str, id: &str) -> String {
        format!("/calendars/{}/events/{}", segment(calendar), segment(id))
    }

    fn read(&self, calendar: &str, item: &Value) -> Option<Event> {
        if item["status"] == "cancelled" {
            return None;
        }
        let (start, end) = stretch(when(&item["start"])?, when(&item["end"])?)?;
        let guests: Vec<Guest> = item["attendees"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|guest| guest["resource"] != true && guest["self"] != true)
            .map(person)
            .filter(|guest| !guest.email.is_empty())
            .take(MOST_GUESTS)
            .collect();
        let own = own(item);
        let mine = item["organizer"]["self"] == true;
        let private = item["summary"].is_null() && item["visibility"] == "private";
        let place = short(text(&item["location"]), MOST_IN_A_LINE);
        let notes = short(plain(&text(&item["description"])), MOST_NOTES);
        let video = item["conferenceData"]["entryPoints"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|entry| entry["entryPointType"] == "video")
            .and_then(|entry| entry["uri"].as_str())
            .or_else(|| item["hangoutLink"].as_str())
            .and_then(link);
        Some(Event {
            id: item["id"].as_str()?.to_string(),
            account: self.0.account.clone(),
            calendar: calendar.to_string(),
            uid: text(&item["iCalUID"]),
            series: item["recurringEventId"].as_str().map(String::from),
            original: when(&item["originalStartTime"]),
            title: short(text(&item["summary"]), MOST_IN_A_LINE),
            start,
            end,
            join: video.or_else(|| join_in(&place, &notes)),
            place,
            notes,
            page: item["htmlLink"].as_str().and_then(link),
            organizer: item["organizer"]
                .is_object()
                .then(|| person(&item["organizer"])),
            guests,
            mine,
            can_change: mine || item["guestsCanModify"] == true,
            answer: own
                .filter(|_| !mine)
                .map(|own| answer(&own["responseStatus"])),
            free: item["transparency"] == "transparent",
            private,
            reminder: item["reminders"]["overrides"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|reminder| reminder["minutes"].as_u64())
                .min()
                .and_then(|minutes| u32::try_from(minutes).ok()),
        })
    }

    /// A new event, as Google takes it.
    fn made(&self, calendar: &str, draft: &Draft) -> Value {
        let zone = zone();
        let mut guests: Vec<Value> = draft.guests.iter().map(guest).collect();
        if !guests.is_empty() && self.is_own(calendar) {
            guests.push(self.user());
        }
        let mut body = json!({
            "id": draft.key,
            "summary": draft.title,
            "location": draft.place,
            "description": draft.notes,
            "start": time(draft.start, &zone),
            "end": time(draft.end, &zone),
            "reminders": reminders(draft.reminder),
            "attendees": guests,
        });
        if let Some(rule) = rule(draft.repeat) {
            body["recurrence"] = json!([format!("RRULE:{rule}")]);
        }
        if draft.video {
            body["conferenceData"] = json!({"createRequest": {
                "requestId": draft.key,
                "conferenceSolutionKey": {"type": "hangoutsMeet"},
            }});
        }
        body
    }

    /// Only what changes, in the event as it is `now` at Google: notes it keeps as HTML, and
    /// guests with their answers, are left as they are unless the user touched them.
    fn changed(&self, calendar: &str, changes: &Changes, now: &Value) -> Value {
        let mut body = json!({});
        if let Some(title) = changes.title {
            body["summary"] = json!(title);
        }
        if let Some((start, end)) = changes.times {
            let zone = now["start"]["timeZone"]
                .as_str()
                .map_or_else(zone, String::from);
            body["start"] = time(start, &zone);
            body["end"] = time(end, &zone);
        }
        if let Some(place) = changes.place {
            body["location"] = json!(place);
        }
        if let Some(notes) = changes.notes {
            body["description"] = json!(notes);
        }
        if let Some(reminder) = changes.reminder {
            body["reminders"] = reminders(reminder);
        }
        if changes.change_guests() {
            let mut guests = changes.invite(
                &now["attendees"],
                |known| text(&known["email"]),
                |known, optional| known["optional"] = json!(optional),
                guest,
            );
            // Google wants the organizer among the guests, once there are some.
            let named = guests.iter().any(|known| {
                known["self"] == true || same_address(&text(&known["email"]), &self.0.email)
            });
            if !guests.is_empty() && !named && self.is_own(calendar) {
                guests.push(self.user());
            }
            body["attendees"] = json!(guests);
        }
        body
    }

    /// The account's own calendar, which has its address: in one made besides it, the
    /// calendar itself is its events' organizer.
    fn is_own(&self, calendar: &str) -> bool {
        same_address(calendar, &self.0.email)
    }

    fn user(&self) -> Value {
        json!({"email": self.0.email, "responseStatus": status(Answer::Yes)})
    }

    fn readable(&self, calendar: &str, answer: &Value) -> Result<Event> {
        self.read(calendar, answer)
            .ok_or_else(|| anyhow!("Google's answer was not readable"))
    }

    /// The event as it is by now. `Gone` when it was cancelled, and only then: one that cannot
    /// be read is still there.
    fn there(&self, calendar: &str, now: &Value) -> Result<Event> {
        match now["status"] == "cancelled" {
            true => Err(Gone.into()),
            false => self.readable(calendar, now),
        }
    }
}

impl Provider for Google {
    fn calendars(&self) -> Result<Vec<Calendar>> {
        let mut calendars = Vec::new();
        let mut page = String::new();
        for _ in 0..MAX_PAGES {
            let mut query = vec![("maxResults", "250")];
            if !page.is_empty() {
                query.push(("pageToken", &page));
            }
            let answer = self.0.get("/users/me/calendarList", &query)?;
            for item in answer["items"].as_array().into_iter().flatten() {
                let role = item["accessRole"].as_str().unwrap_or_default();
                let Some(id) = item["id"].as_str() else {
                    continue;
                };
                if item["deleted"] == true {
                    continue;
                }
                let primary = item["primary"] == true;
                calendars.push(Calendar {
                    id: id.to_string(),
                    account: self.0.account.clone(),
                    name: item["summaryOverride"]
                        .as_str()
                        .or_else(|| item["summary"].as_str())
                        .unwrap_or(id)
                        .to_string(),
                    color: item["backgroundColor"].as_str().and_then(color),
                    writable: role == "owner" || role.starts_with("writer"),
                    primary,
                    shown: item["selected"] == true,
                    video: item["conferenceProperties"]["allowedConferenceSolutionTypes"]
                        .as_array()
                        .is_some_and(|kinds| kinds.iter().any(|kind| kind == "hangoutsMeet")),
                    own: primary || (role == "owner" && id.ends_with(MADE)),
                    answers: primary,
                });
            }
            page = text(&answer["nextPageToken"]);
            if page.is_empty() {
                return Ok(calendars);
            }
        }
        Err(self.0.too_long())
    }

    fn events(&self, calendar: &str, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Event>> {
        let path = format!("/calendars/{}/events", segment(calendar));
        let stamp = |at: DateTime<Utc>| at.to_rfc3339_opts(SecondsFormat::Secs, true);
        let (from, to) = (stamp(from), stamp(to));
        let mut events = Vec::new();
        let mut page = String::new();
        for _ in 0..MAX_PAGES {
            // Where someone works that day is not an event: it is left out.
            let mut query = vec![
                ("singleEvents", "true"),
                ("maxResults", "2500"),
                ("timeMin", from.as_str()),
                ("timeMax", to.as_str()),
                ("eventTypes", "default"),
                ("eventTypes", "focusTime"),
                ("eventTypes", "fromGmail"),
                ("eventTypes", "outOfOffice"),
                ("eventTypes", "birthday"),
            ];
            if !page.is_empty() {
                query.push(("pageToken", &page));
            }
            let answer = self.0.get(&path, &query)?;
            events.extend(
                answer["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|item| self.read(calendar, item)),
            );
            page = text(&answer["nextPageToken"]);
            if page.is_empty() {
                return Ok(events);
            }
        }
        Err(self.0.too_long())
    }

    fn create(&self, calendar: &str, draft: &Draft) -> Result<Event> {
        let body = self.made(calendar, draft);
        let made = twice(|| {
            self.0.ask(
                "POST",
                &format!("/calendars/{}/events", segment(calendar)),
                &[("sendUpdates", "all"), ("conferenceDataVersion", "1")],
                &[],
                Some(&body),
            )
        });
        let answer = match made {
            // Its id is taken: the first answer got lost, and the event was made.
            Err(error) if error.is::<super::Changed>() => {
                self.0.get(&Self::event_path(calendar, &draft.key), &[])?
            }
            answer => answer?,
        };
        self.readable(calendar, &answer)
    }

    fn update(&self, event: &Event, draft: &Draft) -> Result<Event> {
        let path = Self::event_path(&event.calendar, &event.id);
        twice(|| {
            let now = self.0.get(&path, &[])?;
            let known = self.there(&event.calendar, &now)?;
            let changes = Changes::between(event, draft, &known)?;
            if changes.is_none() {
                return Ok(known);
            }
            if changes.concern_guests() {
                names_every_guest(&now)?;
            }
            let tell = if changes.concern_guests() {
                "all"
            } else {
                "none"
            };
            let answer = self.0.ask(
                "PATCH",
                &path,
                &[("sendUpdates", tell)],
                &version(&now),
                Some(&self.changed(&event.calendar, &changes, &now)),
            )?;
            self.readable(&event.calendar, &answer)
        })
    }

    fn delete(&self, event: &Event, times: Times) -> Result<()> {
        let path = Self::event_path(&event.calendar, times.id_of(event));
        deleted(twice(|| {
            let mut now = Value::Null;
            if event.mine {
                now = self.0.get(&path, &[])?;
                let known = self.there(&event.calendar, &now)?;
                names_every_guest(&now)?;
                knows_who_loses(event, &known.guests, times)?;
            }
            let tell = [("sendUpdates", "all")];
            self.0.ask("DELETE", &path, &tell, &version(&now), None)
        }))
    }

    fn answer(&self, event: &Event, answer: Answer, times: Times) -> Result<()> {
        if !self.is_own(&event.calendar) {
            return Err(NotAllowed.into());
        }
        let path = Self::event_path(&event.calendar, times.id_of(event));
        // Invited by another of their addresses, the user answers for that one.
        let now = self.0.get(&path, &[])?;
        let before = own(&now).cloned().ok_or(NotAllowed)?;
        let address = text(&before["email"]);
        // `attendeesOmitted`: only this guest's answer changes, the others stay as they are.
        let body = json!({
            "attendeesOmitted": true,
            "attendees": [{"email": address, "responseStatus": status(answer)}],
        });
        let tell = || {
            self.0
                .ask("PATCH", &path, &[("sendUpdates", "all")], &[], Some(&body))
        };
        match tell() {
            // Asked twice, whoever is told would hear it twice: it is only when the answer
            // reads as it was before.
            Err(error) if error.is::<Unsure>() => {
                let now = self.0.get(&path, &[]).unwrap_or_default();
                let said = own(&now).map(|own| (&own["email"], &own["responseStatus"]));
                let was = (&before["email"], &before["responseStatus"]);
                match said {
                    Some((whose, said)) if whose == was.0 && said == status(answer) => Ok(()),
                    Some(said) if said == was && was.1.is_string() => tell().map(drop),
                    _ => Err(error),
                }
            }
            told => told.map(drop),
        }
    }
}

/// Changed only while it is the version just read.
fn version(now: &Value) -> Vec<(&str, &str)> {
    now["etag"]
        .as_str()
        .map(|etag| ("If-Match", etag))
        .into_iter()
        .collect()
}

/// `NotAllowed` when Google leaves guests out of `now`: they would hear of what is done to it,
/// and the user cannot know who they are.
fn names_every_guest(now: &Value) -> Result<()> {
    match now["attendeesOmitted"] == true {
        true => Err(NotAllowed.into()),
        false => Ok(()),
    }
}

/// The user among the guests, as the calendar this copy is in.
fn own(item: &Value) -> Option<&Value> {
    let guests = item["attendees"].as_array()?;
    guests.iter().find(|guest| guest["self"] == true)
}

fn reminders(reminder: Option<u32>) -> Value {
    let overrides: Vec<Value> = reminder
        .map(|minutes| json!({"method": "popup", "minutes": minutes}))
        .into_iter()
        .collect();
    json!({"useDefault": false, "overrides": overrides})
}

fn when(value: &Value) -> Option<When> {
    if let Some(day) = value["date"].as_str() {
        return NaiveDate::parse_from_str(day, "%Y-%m-%d")
            .ok()
            .map(When::Day);
    }
    let at = DateTime::parse_from_rfc3339(value["dateTime"].as_str()?).ok()?;
    Some(When::At(at.with_timezone(&Utc)))
}

fn time(when: When, zone: &str) -> Value {
    match when {
        When::Day(day) => json!({"date": day.to_string(), "dateTime": null}),
        When::At(at) => json!({
            "dateTime": at.with_timezone(&Local).to_rfc3339_opts(SecondsFormat::Secs, false),
            "timeZone": zone,
            "date": null,
        }),
    }
}

fn answer(status: &Value) -> Answer {
    match status.as_str() {
        Some("accepted") => Answer::Yes,
        Some("tentative") => Answer::Maybe,
        Some("declined") => Answer::No,
        _ => Answer::Waiting,
    }
}

fn status(answer: Answer) -> &'static str {
    match answer {
        Answer::Waiting => "needsAction",
        Answer::Yes => "accepted",
        Answer::Maybe => "tentative",
        Answer::No => "declined",
    }
}

fn person(value: &Value) -> Guest {
    Guest {
        email: line(&value["email"]),
        name: line(&value["displayName"]),
        answer: answer(&value["responseStatus"]),
        optional: value["optional"] == true,
    }
}

fn guest(guest: &Guest) -> Value {
    let mut value = json!({
        "email": guest.email,
        "optional": guest.optional,
        "responseStatus": status(guest.answer),
    });
    if !guest.name.is_empty() {
        value["displayName"] = json!(guest.name);
    }
    value
}

/// How an event repeats, as iCalendar's RRULE. Zoho takes the same.
pub(super) fn rule(repeat: Repeat) -> Option<&'static str> {
    Some(match repeat {
        Repeat::Never => return None,
        Repeat::Daily => "FREQ=DAILY",
        Repeat::Weekdays => "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR",
        Repeat::Weekly => "FREQ=WEEKLY",
        Repeat::Monthly => "FREQ=MONTHLY",
        Repeat::Yearly => "FREQ=YEARLY",
    })
}

/// Whether notes are HTML: one tag that notes are written with is in them. An address or a
/// sum between `<` and `>` is text.
fn is_html(notes: &str) -> bool {
    const TAGS: [&str; 24] = [
        "a",
        "b",
        "br",
        "blockquote",
        "body",
        "code",
        "div",
        "em",
        "font",
        "h1",
        "h2",
        "h3",
        "hr",
        "html",
        "i",
        "img",
        "li",
        "ol",
        "p",
        "pre",
        "span",
        "strong",
        "u",
        "ul",
    ];
    notes.split('<').skip(1).any(|after| {
        let Some((tag, _)) = after.split_once('>') else {
            return false;
        };
        let name = tag
            .trim_start_matches('/')
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or_default();
        TAGS.iter().any(|known| known.eq_ignore_ascii_case(name))
    })
}

/// Notes that may be HTML, as text.
pub(super) fn plain(notes: &str) -> String {
    if !is_html(notes) {
        return notes.to_string();
    }
    html2text::config::plain_no_decorate()
        .string_from_read(notes.as_bytes(), 10_000)
        .map(|text| text.trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::Service;
    use crate::calendar::api::for_tests;
    use crate::fetching::serve::{Reply, Server};

    const EVENTS: &str = "/calendar/v3/calendars/ana%40example.com/events";

    fn google() -> Google {
        Google(for_tests(Service::Google))
    }

    fn invited() -> Value {
        json!({
            "id": "e1_20261222T090000Z",
            "recurringEventId": "e1",
            "iCalUID": "e1@google.com",
            "status": "confirmed",
            "etag": "\"7\"",
            "originalStartTime": {"dateTime": "2026-12-22T10:00:00+01:00"},
            "summary": "Roadmap",
            "description": "<p>Bring <b>notes</b></p>",
            "start": {"dateTime": "2026-12-22T10:00:00+01:00", "timeZone": "Europe/Paris"},
            "end": {"dateTime": "2026-12-22T11:00:00+01:00", "timeZone": "Europe/Paris"},
            "htmlLink": "https://www.google.com/calendar/event?eid=1",
            "organizer": {"email": "leo@example.com", "displayName": "Leo"},
            "attendees": [
                {"email": "leo@example.com", "responseStatus": "accepted", "organizer": true},
                {"email": "ana@example.com", "self": true, "responseStatus": "needsAction"},
                {"email": "room@resource.calendar.google.com", "resource": true},
            ],
            "conferenceData": {"entryPoints": [
                {"entryPointType": "phone", "uri": "tel:+33"},
                {"entryPointType": "video", "uri": "https://meet.google.com/abc"},
            ]},
        })
    }

    #[test]
    fn an_invitation_says_who_asked_and_that_it_waits_for_an_answer() {
        let event = google().read("ana@example.com", &invited()).unwrap();
        assert_eq!(event.title, "Roadmap");
        assert_eq!(event.notes, "Bring notes".to_string());
        assert_eq!(event.answer, Some(Answer::Waiting));
        assert!(!event.mine);
        assert_eq!(event.series.as_deref(), Some("e1"));
        assert_eq!(event.original, Some(event.start));
        assert_eq!(event.join.as_deref(), Some("https://meet.google.com/abc"));
        let guests: Vec<&str> = event.guests.iter().map(|g| g.email.as_str()).collect();
        assert_eq!(guests, ["leo@example.com"]);
        assert_eq!(
            event.start,
            When::At("2026-12-22T09:00:00Z".parse().unwrap())
        );
        let mut cancelled = invited();
        cancelled["status"] = json!("cancelled");
        assert!(google().read("c", &cancelled).is_none());
    }

    #[test]
    fn every_page_is_read_with_each_time_of_a_repeating_event_on_its_own() {
        let server = Server::start(&["www.googleapis.com"]);
        server.handle(|asked| {
            let next = asked.path.contains("pageToken=p2");
            Some(Reply::json(
                200,
                &if next {
                    json!({"items": [{"id": "d", "summary": "Day off",
                        "start": {"date": "2026-12-24"}, "end": {"date": "2026-12-26"}}]})
                } else {
                    json!({"items": [invited()], "nextPageToken": "p2"})
                },
            ))
        });
        let (from, to) = (
            "2026-12-01T00:00:00Z".parse().unwrap(),
            "2027-01-01T00:00:00Z".parse().unwrap(),
        );
        let events = google().events("ana@example.com", from, to).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(
            (events[1].start, events[1].end),
            (
                When::Day("2026-12-24".parse().unwrap()),
                When::Day("2026-12-26".parse().unwrap())
            )
        );
        let asked = &server.log()[0].path;
        assert!(asked.starts_with(EVENTS), "{asked}");
        for part in [
            "singleEvents=true",
            "timeMin=2026-12-01T00%3A00%3A00Z",
            "timeMax=2027-01-01T00%3A00%3A00Z",
        ] {
            assert!(asked.contains(part), "{part} in {asked}");
        }
        assert!(!asked.contains("workingLocation"));
    }

    #[test]
    fn a_colleagues_calendar_the_user_may_write_in_is_not_their_time() {
        let server = Server::start(&["www.googleapis.com"]);
        server.handle(|_| {
            Some(Reply::json(
                200,
                &json!({"items": [
                    {"id": "ana@example.com", "accessRole": "owner", "primary": true},
                    {"id": "gym@group.calendar.google.com", "accessRole": "owner"},
                    {"id": "leo@example.com", "accessRole": "owner"},
                    {"id": "team@group.calendar.google.com", "accessRole": "writer"},
                    {"id": "fr#holiday@group.v.calendar.google.com", "accessRole": "reader"},
                ]}),
            ))
        });
        let calendars = google().calendars().unwrap();
        let what = calendars.iter().map(|c| (c.own, c.answers, c.writable));
        assert_eq!(
            what.collect::<Vec<_>>(),
            [
                (true, true, true),
                (true, false, true),
                (false, false, true),
                (false, false, true),
                (false, false, false),
            ]
        );
    }

    fn draft() -> Draft {
        let start = "2026-12-22T09:00:00Z".parse().unwrap();
        Draft {
            key: "0a1b2c3d".into(),
            title: "Roadmap".into(),
            start: When::At(start),
            end: When::At(start + chrono::Duration::hours(1)),
            place: String::new(),
            notes: String::new(),
            guests: vec![Guest {
                email: "leo@example.com".into(),
                ..Guest::default()
            }],
            repeat: Repeat::Weekly,
            reminder: Some(10),
            video: true,
        }
    }

    fn sent(server: &Server) -> Vec<crate::fetching::serve::Asked> {
        let mut log = server.log();
        log.retain(|asked| asked.method != "GET");
        log
    }

    #[test]
    fn a_new_event_invites_its_guests_and_keeps_the_user_in_it() {
        let server = Server::start(&["www.googleapis.com"]);
        server.handle(|_| Some(Reply::json(200, &invited())));
        google().create("ana@example.com", &draft()).unwrap();
        let asked = &server.log()[0];
        assert_eq!(asked.method, "POST");
        assert!(asked.path.contains("sendUpdates=all"));
        assert!(asked.path.contains("conferenceDataVersion=1"));
        let sent = asked.json();
        assert_eq!(sent["attendees"][0]["email"], "leo@example.com");
        assert_eq!(sent["attendees"][1]["email"], "ana@example.com");
        assert_eq!(sent["attendees"][1]["responseStatus"], "accepted");
        assert_eq!(sent["recurrence"], json!(["RRULE:FREQ=WEEKLY"]));
        assert_eq!(sent["reminders"]["overrides"][0]["minutes"], 10);
        assert!(sent["start"]["timeZone"].is_string());
    }

    #[test]
    fn an_event_asked_for_twice_is_made_once() {
        let server = Server::start(&["www.googleapis.com"]);
        let made = std::sync::Mutex::new(false);
        server.handle(move |asked| {
            let mut made = made.lock().unwrap();
            Some(match (asked.method.as_str(), *made) {
                ("POST", false) => {
                    *made = true;
                    Reply::status(502)
                }
                ("POST", true) => Reply::status(409),
                _ => Reply::json(200, &invited()),
            })
        });
        let event = google().create("ana@example.com", &draft()).unwrap();
        assert_eq!(event.title, "Roadmap");
        let log = server.log();
        assert_eq!(log.len(), 3);
        assert_eq!(log[0].json()["id"], "0a1b2c3d");
        assert_eq!(log[1].json()["id"], "0a1b2c3d");
        assert!(log[2].path.ends_with("/0a1b2c3d"));
    }

    #[test]
    fn moving_an_event_touches_nothing_else_of_it() {
        let server = Server::start(&["www.googleapis.com"]);
        server.handle(|_| Some(Reply::json(200, &invited())));
        let event = google().read("ana@example.com", &invited()).unwrap();
        let mut draft = Draft::of(&event);
        draft.start = When::At("2026-12-22T13:00:00Z".parse().unwrap());
        draft.end = When::At("2026-12-22T14:00:00Z".parse().unwrap());
        google().update(&event, &draft).unwrap();
        let asked = &sent(&server)[0];
        assert_eq!(asked.method, "PATCH");
        assert_eq!(asked.header("if-match"), Some("\"7\""));
        let sent = asked.json();
        let fields: Vec<&String> = sent.as_object().unwrap().keys().collect();
        assert_eq!(fields, ["end", "start"]);
        assert_eq!(sent["start"]["timeZone"], "Europe/Paris");
    }

    #[test]
    fn a_change_made_elsewhere_meanwhile_is_not_undone() {
        let server = Server::start(&["www.googleapis.com"]);
        let mut moved = invited();
        moved["start"]["dateTime"] = json!("2026-12-23T10:00:00+01:00");
        moved["end"]["dateTime"] = json!("2026-12-23T11:00:00+01:00");
        let now = moved.clone();
        server.handle(move |_| Some(Reply::json(200, &now)));
        let event = google().read("ana@example.com", &invited()).unwrap();
        let mut renamed = Draft::of(&event);
        renamed.title = "Plans".into();
        google().update(&event, &renamed).unwrap();
        assert_eq!(sent(&server)[0].json(), json!({"summary": "Plans"}));
        let mut later = Draft::of(&event);
        later.start = When::At("2026-12-22T13:00:00Z".parse().unwrap());
        later.end = When::At("2026-12-22T14:00:00Z".parse().unwrap());
        let refused = google().update(&event, &later).unwrap_err();
        assert!(refused.is::<crate::calendar::Changed>());
        assert_eq!(sent(&server).len(), 1);
    }

    #[test]
    fn inviting_someone_keeps_the_room_and_what_the_others_answered() {
        let server = Server::start(&["www.googleapis.com"]);
        server.handle(|_| Some(Reply::json(200, &invited())));
        let mut event = google().read("ana@example.com", &invited()).unwrap();
        event.guests[0].answer = Answer::Waiting;
        let mut draft = Draft::of(&event);
        draft.guests.push(Guest {
            email: "zoe@example.com".into(),
            ..Guest::default()
        });
        google().update(&event, &draft).unwrap();
        let mut everyone = invited()["attendees"].as_array().unwrap().clone();
        everyone.push(json!({
            "email": "zoe@example.com", "optional": false, "responseStatus": "needsAction"}));
        assert_eq!(sent(&server)[0].json(), json!({"attendees": everyone}));
        draft.guests.remove(0);
        google().update(&event, &draft).unwrap();
        everyone.remove(0);
        assert_eq!(sent(&server)[1].json(), json!({"attendees": everyone}));
    }

    #[test]
    fn a_reminder_alone_tells_no_guest() {
        let server = Server::start(&["www.googleapis.com"]);
        server.handle(|_| Some(Reply::json(200, &invited())));
        let event = google().read("ana@example.com", &invited()).unwrap();
        let mut draft = Draft::of(&event);
        google().update(&event, &draft).unwrap();
        assert!(sent(&server).is_empty());
        draft.reminder = Some(5);
        google().update(&event, &draft).unwrap();
        assert!(sent(&server)[0].path.ends_with("sendUpdates=none"));
    }

    #[test]
    fn an_answer_is_for_the_address_invited_and_never_a_colleagues() {
        let server = Server::start(&["www.googleapis.com"]);
        let mut item = invited();
        item["attendees"][1]["email"] = json!("ana.b@example.com");
        let now = item.clone();
        server.handle(move |_| Some(Reply::json(200, &now)));
        let event = google().read("ana@example.com", &item).unwrap();
        google().answer(&event, Answer::Yes, Times::This).unwrap();
        let told = sent(&server)[0].json();
        assert_eq!(told["attendeesOmitted"], true);
        assert_eq!(
            told["attendees"],
            json!([{"email": "ana.b@example.com", "responseStatus": "accepted"}])
        );
        let theirs = google().read("pat@example.com", &item).unwrap();
        let refused = google().answer(&theirs, Answer::No, Times::This);
        assert!(refused.unwrap_err().is::<NotAllowed>());
        assert_eq!(sent(&server).len(), 1);
        // The whole series is answered by its own id.
        google().answer(&event, Answer::No, Times::All).unwrap();
        let ids: Vec<bool> = sent(&server)
            .iter()
            .map(|asked| asked.path.contains("/events/e1?"))
            .collect();
        assert_eq!(ids, [false, true]);
    }

    #[test]
    fn an_answer_whose_reply_got_lost_is_looked_at_before_it_is_sent_again() {
        let event = google().read("ana@example.com", &invited()).unwrap();
        for (taken, times) in [(true, 1), (false, 2)] {
            let server = Server::start(&["www.googleapis.com"]);
            server.handle(move |asked| {
                let mut now = invited();
                if taken {
                    now["attendees"][1]["responseStatus"] = json!("declined");
                }
                Some(match asked.method.as_str() {
                    "PATCH" => Reply::status(502),
                    _ => Reply::json(200, &now),
                })
            });
            let told = google().answer(&event, Answer::No, Times::This);
            assert_eq!(told.is_ok(), taken);
            assert_eq!(sent(&server).len(), times);
        }
    }

    #[test]
    fn an_answer_is_not_sent_again_when_what_it_was_before_cannot_be_read() {
        let event = google().read("ana@example.com", &invited()).unwrap();
        type Edit = fn(&mut Value);
        let edits: [Edit; 4] = [
            |own| own["responseStatus"] = json!(null),
            |own| own["email"] = json!("ana@example.org"),
            |own| own["responseStatus"] = json!("tentative"),
            |own| own["self"] = json!(false),
        ];
        for edit in edits {
            let server = Server::start(&["www.googleapis.com"]);
            let asked_for = std::sync::atomic::AtomicBool::new(false);
            server.handle(move |asked| {
                let mut now = invited();
                if asked.method == "PATCH" {
                    asked_for.store(true, std::sync::atomic::Ordering::SeqCst);
                    return Some(Reply::status(502));
                }
                if asked_for.load(std::sync::atomic::Ordering::SeqCst) {
                    edit(&mut now["attendees"][1]);
                }
                Some(Reply::json(200, &now))
            });
            let told = google().answer(&event, Answer::No, Times::This);
            assert!(told.unwrap_err().is::<Unsure>());
            assert_eq!(sent(&server).len(), 1);
        }
    }

    #[test]
    fn someone_invited_elsewhere_meanwhile_hears_of_nothing() {
        let mut mine = invited();
        mine["organizer"] = json!({"email": "ana@example.com", "self": true});
        let event = google().read("ana@example.com", &mine).unwrap();
        let eve = json!({"email": "eve@example.com", "responseStatus": "needsAction"});
        mine["attendees"].as_array_mut().unwrap().push(eve);
        let mut left_out = mine.clone();
        left_out["attendees"].as_array_mut().unwrap().pop();
        left_out["attendeesOmitted"] = json!(true);
        for now in [mine, left_out] {
            let server = Server::start(&["www.googleapis.com"]);
            server.handle(move |_| Some(Reply::json(200, &now)));
            let mut draft = Draft::of(&event);
            draft.title = "Raises".into();
            assert!(google().update(&event, &draft).is_err());
            draft.guests.push(Guest {
                email: "pat@example.com".into(),
                ..Guest::default()
            });
            assert!(google().update(&event, &draft).is_err());
            assert!(google().delete(&event, Times::This).is_err());
            assert!(sent(&server).is_empty());
        }
    }

    #[test]
    fn someone_invited_here_and_elsewhere_is_no_stranger() {
        let server = Server::start(&["www.googleapis.com"]);
        let mut mine = invited();
        mine["organizer"] = json!({"email": "ana@example.com", "self": true});
        let event = google().read("ana@example.com", &mine).unwrap();
        let pat = json!({"email": "Pat@example.com", "responseStatus": "needsAction"});
        mine["attendees"].as_array_mut().unwrap().push(pat);
        server.handle(move |_| Some(Reply::json(200, &mine)));
        let mut draft = Draft::of(&event);
        draft.title = "Raises".into();
        draft.guests.push(Guest {
            email: "pat@example.com".into(),
            ..Guest::default()
        });
        google().update(&event, &draft).unwrap();
        assert_eq!(sent(&server)[0].json()["summary"], "Raises");
    }

    #[test]
    fn more_guests_than_are_read_hear_of_nothing() {
        let server = Server::start(&["www.googleapis.com"]);
        let mut mine = invited();
        mine["organizer"] = json!({"email": "ana@example.com", "self": true});
        let many = (0..=MOST_GUESTS).map(|i| json!({"email": format!("g{i}@example.com")}));
        mine["attendees"] = many.collect();
        let event = google().read("ana@example.com", &mine).unwrap();
        server.handle(move |_| Some(Reply::json(200, &mine)));
        let mut draft = Draft::of(&event);
        draft.title = "Raises".into();
        let renamed = google().update(&event, &draft).unwrap_err();
        let deleted = google().delete(&event, Times::This).unwrap_err();
        for refused in [renamed, deleted] {
            assert!(refused.is::<NotAllowed>());
        }
        assert!(sent(&server).is_empty());
    }

    #[test]
    fn a_meeting_is_deleted_as_it_was_just_read_and_never_when_it_cannot_be() {
        let mut mine = invited();
        mine["organizer"] = json!({"email": "ana@example.com", "self": true});
        let event = google().read("ana@example.com", &mine).unwrap();
        let mut unreadable = mine.clone();
        unreadable["start"] = json!({"dateTime": "tomorrow"});
        let mut called_off = mine.clone();
        called_off["status"] = json!("cancelled");
        for (now, is_done, asked) in [
            (mine, true, 1),
            (unreadable, false, 0),
            (called_off, true, 0),
        ] {
            let server = Server::start(&["www.googleapis.com"]);
            let etag = now["etag"].as_str().map(String::from);
            assert!(etag.is_some());
            server.handle(move |_| Some(Reply::json(200, &now)));
            assert_eq!(google().delete(&event, Times::This).is_ok(), is_done);
            let sent = sent(&server);
            assert_eq!(sent.len(), asked);
            assert!(
                sent.iter()
                    .all(|asked| asked.header("if-match") == etag.as_deref())
            );
        }
    }

    #[test]
    fn guests_the_user_has_not_seen_hear_of_nothing() {
        let server = Server::start(&["www.googleapis.com"]);
        let mut mine = invited();
        mine["organizer"] = json!({"email": "ana@example.com", "self": true});
        let now = mine.clone();
        server.handle(move |_| Some(Reply::json(200, &now)));
        mine["attendees"] = json!(null);
        let event = google().read("ana@example.com", &mine).unwrap();
        let mut draft = Draft::of(&event);
        draft.title = "Raises".into();
        let renamed = google().update(&event, &draft).unwrap_err();
        let deleted = google().delete(&event, Times::This).unwrap_err();
        for refused in [renamed, deleted] {
            assert!(refused.is::<crate::calendar::Changed>());
        }
        assert!(sent(&server).is_empty());
        draft = Draft::of(&event);
        draft.reminder = Some(5);
        google().update(&event, &draft).unwrap();
        assert!(sent(&server)[0].path.ends_with("sendUpdates=none"));
    }

    #[test]
    fn a_guest_who_may_change_a_meeting_is_still_a_guest() {
        let mut item = invited();
        item["guestsCanModify"] = json!(true);
        let event = google().read("ana@example.com", &item).unwrap();
        assert!(event.can_change && !event.mine);
        assert_eq!(event.answer, Some(Answer::Waiting));
    }

    #[test]
    fn a_whole_series_is_deleted_by_its_own_id_and_what_is_gone_is_deleted() {
        let server = Server::start(&["www.googleapis.com"]);
        server.handle(|_| Some(Reply::status(204)));
        let event = google().read("ana@example.com", &invited()).unwrap();
        google().delete(&event, Times::This).unwrap();
        google().delete(&event, Times::All).unwrap();
        let paths: Vec<String> = server.log().into_iter().map(|asked| asked.path).collect();
        assert_eq!(
            paths,
            [
                format!("{EVENTS}/e1_20261222T090000Z?sendUpdates=all"),
                format!("{EVENTS}/e1?sendUpdates=all")
            ]
        );
        server.handle(|_| Some(Reply::status(410)));
        google().delete(&event, Times::This).unwrap();
    }

    #[test]
    fn what_cannot_be_an_event_is_left_out_and_what_is_too_long_is_cut() {
        let mut item = invited();
        item["summary"] = json!("é".repeat(5_000));
        let event = google().read("ana@example.com", &item).unwrap();
        assert_eq!(event.title.chars().count(), MOST_IN_A_LINE);
        item["end"] = json!({"date": "2026-12-23"});
        assert!(google().read("ana@example.com", &item).is_none());
        item["end"] = json!({"dateTime": "2026-12-22T09:00:00+01:00"});
        assert!(google().read("ana@example.com", &item).is_none());
    }

    #[test]
    fn notes_are_html_only_with_a_tag_in_them() {
        assert_eq!(plain("see <img src=x> there"), "see there");
        for text in [
            "2 < 3 and 5 > 4",
            "Ana <ana@example.com>",
            "<https://a.example>",
        ] {
            assert_eq!(plain(text), text);
        }
    }

    #[test]
    fn more_pages_than_are_read_is_no_answer() {
        let server = Server::start(&["www.googleapis.com"]);
        server.handle(|_| {
            Some(Reply::json(
                200,
                &json!({"items": [], "nextPageToken": "more"}),
            ))
        });
        let at = "2026-12-01T00:00:00Z".parse().unwrap();
        assert!(google().events("c", at, at).is_err());
        assert_eq!(server.requests(), MAX_PAGES);
    }
}
