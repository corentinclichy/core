//! Microsoft 365 and Outlook.com calendars (Microsoft Graph), with `Calendars.ReadWrite`.

use anyhow::{Result, anyhow};
use chrono::{
    DateTime, Datelike as _, Local, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone as _, Utc,
};
use serde_json::{Value, json};

use super::api::{Api, MAX_PAGES, segment, text};
use super::{Answer, Calendar, Changes, Draft, Event, Guest, Provider, Repeat, Times, When};
use super::{Gone, MOST_GUESTS, MOST_IN_A_LINE, MOST_NOTES, NotAllowed, Unsure};
use super::{color, deleted, join_in, knows_who_loses, line, link, same_address, short};
use super::{stretch, twice, zone};

/// Times in UTC and notes as text, whatever the mailbox is set to.
const READ: [(&str, &str); 2] = [
    (
        "Prefer",
        "outlook.timezone=\"UTC\", outlook.body-content-type=\"text\"",
    ),
    ("Accept", "application/json"),
];
const FIELDS: &str = "id,iCalUId,seriesMasterId,originalStart,subject,start,end,isAllDay,isCancelled,\
                      isOrganizer,organizer,attendees,location,body,isOnlineMeeting,\
                      onlineMeeting,onlineMeetingUrl,webLink,showAs,sensitivity,responseStatus,\
                      reminderMinutesBeforeStart,isReminderOn";

pub(super) struct Microsoft(pub Api);

impl Microsoft {
    fn read(&self, calendar: &str, item: &Value) -> Option<Event> {
        if item["isCancelled"] == true {
            return None;
        }
        let day = item["isAllDay"] == true;
        let (start, end) = stretch(when(&item["start"], day)?, when(&item["end"], day)?)?;
        let mine = item["isOrganizer"] == true;
        let organizer = item["organizer"]["emailAddress"]
            .is_object()
            .then(|| person(&item["organizer"]));
        let guests: Vec<Guest> = item["attendees"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|guest| guest["type"] != "resource")
            .map(person)
            .filter(|guest| {
                !guest.email.is_empty() && !guest.email.eq_ignore_ascii_case(&self.0.email)
            })
            .take(MOST_GUESTS)
            .collect();
        let place = short(text(&item["location"]["displayName"]), MOST_IN_A_LINE);
        let notes = short(
            text(&item["body"]["content"]).replace("\r\n", "\n"),
            MOST_NOTES,
        );
        let video = item["onlineMeeting"]["joinUrl"]
            .as_str()
            .or_else(|| item["onlineMeetingUrl"].as_str())
            .and_then(link);
        Some(Event {
            id: item["id"].as_str()?.to_string(),
            account: self.0.account.clone(),
            calendar: calendar.to_string(),
            uid: text(&item["iCalUId"]),
            series: item["seriesMasterId"].as_str().map(String::from),
            original: item["originalStart"]
                .as_str()
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .map(|at| match start {
                    When::Day(_) => When::Day(at.date_naive()),
                    When::At(_) => When::At(at.to_utc()),
                }),
            title: short(text(&item["subject"]), MOST_IN_A_LINE),
            start,
            end,
            join: video.or_else(|| join_in(&place, &notes)),
            place,
            notes,
            page: item["webLink"].as_str().and_then(link),
            organizer,
            guests,
            mine,
            can_change: mine,
            answer: (!mine).then(|| answer(&item["responseStatus"]["response"])),
            free: item["showAs"] == "free",
            private: item["sensitivity"] == "private" && !mine && item["subject"].is_null(),
            reminder: (item["isReminderOn"] == true)
                .then(|| item["reminderMinutesBeforeStart"].as_u64())
                .flatten()
                .and_then(|minutes| u32::try_from(minutes).ok()),
        })
    }

    fn ask_for(&self, id: &str) -> Result<Value> {
        self.0
            .ask("GET", &path(id), &[("$select", FIELDS)], &READ, None)
    }

    fn readable(&self, calendar: &str, answer: &Value) -> Result<Event> {
        self.read(calendar, answer)
            .ok_or_else(|| anyhow!("Microsoft's answer was not readable"))
    }

    /// The event as it is by now. `Gone` when it was cancelled, and only then: one that cannot
    /// be read is still there.
    fn there(&self, calendar: &str, now: &Value) -> Result<Event> {
        match now["isCancelled"] == true {
            true => Err(Gone.into()),
            false => self.readable(calendar, now),
        }
    }
}

fn path(id: &str) -> String {
    format!("/events/{}", segment(id))
}

/// A new event, as Graph takes it.
fn made(draft: &Draft) -> Value {
    let zone = zone();
    let mut body = json!({
        // Graph makes one event for one `transactionId`, however often it is asked.
        "transactionId": draft.key,
        "subject": draft.title,
        "location": {"displayName": draft.place},
        "body": {"contentType": "text", "content": draft.notes},
        "isAllDay": draft.start.is_day(),
        "start": time(draft.start, &zone),
        "end": time(draft.end, &zone),
        "attendees": draft.guests.iter().map(guest).collect::<Vec<_>>(),
    });
    remind(&mut body, draft.reminder);
    if let Some(pattern) = pattern(draft.repeat, draft.start) {
        body["recurrence"] = pattern;
    }
    if draft.video {
        body["isOnlineMeeting"] = json!(true);
    }
    body
}

/// Only what changes, in the event as it is `now`: a `location` sent takes the place of every
/// one there, and `attendees` of the rooms too.
fn changed(changes: &Changes, now: &Value) -> Value {
    let mut body = json!({});
    if let Some(title) = changes.title {
        body["subject"] = json!(title);
    }
    if let Some((start, end)) = changes.times {
        let zone = zone();
        body["isAllDay"] = json!(start.is_day());
        body["start"] = time(start, &zone);
        body["end"] = time(end, &zone);
    }
    if let Some(place) = changes.place {
        body["location"] = json!({"displayName": place});
    }
    if let Some(notes) = changes.notes {
        body["body"] = json!({"contentType": "text", "content": notes});
    }
    if let Some(reminder) = changes.reminder {
        remind(&mut body, reminder);
    }
    if changes.change_guests() {
        body["attendees"] = json!(changes.invite(
            &now["attendees"],
            |known| text(&known["emailAddress"]["address"]),
            |known, optional| known["type"] = json!(kind(optional)),
            guest,
        ));
    }
    body
}

fn remind(body: &mut Value, reminder: Option<u32>) {
    body["isReminderOn"] = json!(reminder.is_some());
    if let Some(minutes) = reminder {
        body["reminderMinutesBeforeStart"] = json!(minutes);
    }
}

fn kind(optional: bool) -> &'static str {
    if optional { "optional" } else { "required" }
}

fn guest(guest: &Guest) -> Value {
    json!({
        "emailAddress": {"address": guest.email, "name": guest.name},
        "type": kind(guest.optional),
    })
}

impl Provider for Microsoft {
    fn calendars(&self) -> Result<Vec<Calendar>> {
        let mut calendars = Vec::new();
        let mut answer = self.0.get("/calendars", &[("$top", "100")])?;
        for _ in 0..MAX_PAGES {
            for item in answer["value"].as_array().into_iter().flatten() {
                let Some(id) = item["id"].as_str() else {
                    continue;
                };
                let video = item["defaultOnlineMeetingProvider"]
                    .as_str()
                    .is_some_and(|provider| provider != "unknown");
                // A colleague's, shared with the user, is among their calendars.
                let owner = text(&item["owner"]["address"]);
                let own = owner.is_empty() || same_address(&owner, &self.0.email);
                calendars.push(Calendar {
                    id: id.to_string(),
                    account: self.0.account.clone(),
                    name: text(&item["name"]),
                    color: item["hexColor"]
                        .as_str()
                        .and_then(color)
                        .or_else(|| item["color"].as_str().and_then(named)),
                    writable: item["canEdit"] == true,
                    primary: item["isDefaultCalendar"] == true,
                    shown: true,
                    video,
                    own,
                    answers: own,
                });
            }
            match answer["@odata.nextLink"].as_str() {
                Some(next) => answer = self.0.next(next, &[])?,
                None => return Ok(calendars),
            }
        }
        Err(self.0.too_long())
    }

    fn events(&self, calendar: &str, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Event>> {
        let stamp = |at: DateTime<Utc>| at.to_rfc3339_opts(SecondsFormat::Secs, true);
        let mut answer = self.0.ask(
            "GET",
            &format!("/calendars/{}/calendarView", segment(calendar)),
            &[
                ("startDateTime", &stamp(from)),
                ("endDateTime", &stamp(to)),
                ("$select", FIELDS),
                ("$top", "250"),
            ],
            &READ,
            None,
        )?;
        let mut events = Vec::new();
        for _ in 0..MAX_PAGES {
            events.extend(
                answer["value"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|item| self.read(calendar, item)),
            );
            match answer["@odata.nextLink"].as_str() {
                Some(next) => answer = self.0.next(next, &READ)?,
                None => return Ok(events),
            }
        }
        Err(self.0.too_long())
    }

    fn create(&self, calendar: &str, draft: &Draft) -> Result<Event> {
        let body = made(draft);
        let answer = twice(|| {
            self.0.ask(
                "POST",
                &format!("/calendars/{}/events", segment(calendar)),
                &[],
                &READ,
                Some(&body),
            )
        })?;
        self.readable(calendar, &answer)
    }

    fn update(&self, event: &Event, draft: &Draft) -> Result<Event> {
        twice(|| {
            let now = self.ask_for(&event.id)?;
            let known = self.there(&event.calendar, &now)?;
            let changes = Changes::between(event, draft, &known)?;
            if changes.is_none() {
                return Ok(known);
            }
            if changes.concern_guests() {
                names_guests(&now)?;
            }
            // The notes of an online meeting hold what makes it one.
            if changes.notes.is_some() && now["isOnlineMeeting"] == true {
                return Err(NotAllowed.into());
            }
            let mut headers = READ.to_vec();
            headers.extend(version(&now));
            let answer = self.0.ask(
                "PATCH",
                &path(&event.id),
                &[],
                &headers,
                Some(&changed(&changes, &now)),
            )?;
            self.readable(&event.calendar, &answer)
        })
    }

    fn delete(&self, event: &Event, times: Times) -> Result<()> {
        let id = times.id_of(event);
        deleted(twice(|| {
            let mut now = Value::Null;
            if event.mine {
                now = self.ask_for(id)?;
                let known = self.there(&event.calendar, &now)?;
                names_guests(&now)?;
                knows_who_loses(event, &known.guests, times)?;
            }
            self.0.ask("DELETE", &path(id), &[], &version(&now), None)
        }))
    }

    fn answer(&self, event: &Event, answer: Answer, times: Times) -> Result<()> {
        let action = match answer {
            Answer::Yes => "accept",
            Answer::Maybe => "tentativelyAccept",
            Answer::No => "decline",
            Answer::Waiting => return Err(NotAllowed.into()),
        };
        let id = times.id_of(event);
        let told = self.0.ask(
            "POST",
            &format!("{}/{action}", path(id)),
            &[],
            &[],
            Some(&json!({"sendResponse": true})),
        );
        match told {
            // Asked twice, the organizer would hear it twice: whether they did is read.
            Err(error) if error.is::<Unsure>() => {
                let now = self.ask_for(id).ok();
                let known = now.and_then(|now| self.read(&event.calendar, &now));
                match known.is_some_and(|known| known.answer == Some(answer)) {
                    true => Ok(()),
                    false => Err(error),
                }
            }
            told => told.map(drop),
        }
    }
}

/// Changed only while it is the version just read.
fn version(now: &Value) -> Vec<(&str, &str)> {
    let etag = now["@odata.etag"].as_str();
    etag.map(|etag| ("If-Match", etag)).into_iter().collect()
}

/// Without them in the answer, nobody knows who would hear of a change.
fn names_guests(now: &Value) -> Result<()> {
    match now["attendees"].is_array() {
        true => Ok(()),
        false => Err(anyhow!("Microsoft did not say who is invited")),
    }
}

/// Graph's time, asked for in UTC. An all-day event's is midnight of its day.
fn when(value: &Value, day: bool) -> Option<When> {
    let text = value["dateTime"].as_str()?;
    if day {
        return NaiveDate::parse_from_str(text.get(..10)?, "%Y-%m-%d")
            .ok()
            .map(When::Day);
    }
    NaiveDateTime::parse_from_str(text.trim_end_matches('Z'), "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .map(|at| When::At(at.and_utc()))
}

/// The hour it is in `zone`, this computer's: a repeating event stays at it when the clocks
/// change. The hour that comes twice in autumn has to be said in UTC, as Graph takes no
/// offset beside the zone.
fn time(when: When, zone: &str) -> Value {
    const HOUR: &str = "%Y-%m-%dT%H:%M:%S";
    let (text, zone) = match when {
        When::Day(day) => (format!("{day}T00:00:00"), zone),
        When::At(at) => {
            let here = at.with_timezone(&Local).naive_local();
            match Local.from_local_datetime(&here).single() {
                Some(_) => (here.format(HOUR).to_string(), zone),
                None => (at.format(HOUR).to_string(), "UTC"),
            }
        }
    };
    json!({"dateTime": text, "timeZone": zone})
}

fn answer(response: &Value) -> Answer {
    match response.as_str() {
        Some("accepted" | "organizer") => Answer::Yes,
        Some("tentativelyAccepted") => Answer::Maybe,
        Some("declined") => Answer::No,
        _ => Answer::Waiting,
    }
}

fn person(value: &Value) -> Guest {
    let (email, name) = (
        line(&value["emailAddress"]["address"]),
        line(&value["emailAddress"]["name"]),
    );
    Guest {
        name: if name.eq_ignore_ascii_case(&email) {
            String::new()
        } else {
            name
        },
        email,
        answer: answer(&value["status"]["response"]),
        optional: value["type"] == "optional",
    }
}

fn pattern(repeat: Repeat, start: When) -> Option<Value> {
    const DAYS: [&str; 7] = [
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
    ];
    let day = start.moment().date_naive();
    let on = DAYS[day.weekday().num_days_from_monday() as usize];
    let pattern = match repeat {
        Repeat::Never => return None,
        Repeat::Daily => json!({"type": "daily", "interval": 1}),
        Repeat::Weekdays => json!({
            "type": "weekly",
            "interval": 1,
            "daysOfWeek": &DAYS[..5],
            "firstDayOfWeek": DAYS[0],
        }),
        Repeat::Weekly => json!({
            "type": "weekly",
            "interval": 1,
            "daysOfWeek": [on],
            "firstDayOfWeek": DAYS[0],
        }),
        Repeat::Monthly => {
            json!({"type": "absoluteMonthly", "interval": 1, "dayOfMonth": day.day()})
        }
        Repeat::Yearly => json!({
            "type": "absoluteYearly",
            "interval": 1,
            "dayOfMonth": day.day(),
            "month": day.month(),
        }),
    };
    Some(json!({
        "pattern": pattern,
        "range": {"type": "noEnd", "startDate": day.to_string()},
    }))
}

/// Outlook's named colours, for a calendar without one of its own.
fn named(color: &str) -> Option<u32> {
    Some(match color {
        "lightBlue" => 0x3b82f6,
        "lightGreen" => 0x3fa65a,
        "lightOrange" => 0xe08a2e,
        "lightGray" => 0x8a8f98,
        "lightYellow" => 0xcaa21b,
        "lightTeal" => 0x2a9d8f,
        "lightPink" => 0xd6619b,
        "lightBrown" => 0xa0714f,
        "lightRed" => 0xd9534f,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::Service;
    use crate::calendar::api::for_tests;
    use crate::fetching::serve::{Reply, Server};

    fn microsoft() -> Microsoft {
        Microsoft(for_tests(Service::Microsoft))
    }

    fn invited() -> Value {
        json!({
            "@odata.etag": "W/\"7\"",
            "id": "AAMk/1=",
            "originalStart": "2026-12-22T09:00:00Z",
            "iCalUId": "0400",
            "subject": "Budget",
            "start": {"dateTime": "2026-12-22T09:00:00.0000000", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-22T09:30:00.0000000", "timeZone": "UTC"},
            "isAllDay": false,
            "isOrganizer": false,
            "organizer": {"emailAddress": {"name": "Leo", "address": "leo@example.com"}},
            "attendees": [
                {"type": "required", "status": {"response": "none"},
                 "emailAddress": {"name": "Ana", "address": "Ana@example.com"}},
                {"type": "optional", "status": {"response": "declined"},
                 "emailAddress": {"name": "zoe@example.com", "address": "zoe@example.com"}},
                {"type": "resource", "emailAddress": {"name": "Room", "address": "room@example.com"}},
            ],
            "location": {"displayName": "Room 4"},
            "body": {"contentType": "text", "content": "Numbers\r\nfirst"},
            "onlineMeeting": {"joinUrl": "https://teams.microsoft.com/l/1"},
            "responseStatus": {"response": "tentativelyAccepted"},
            "showAs": "tentative",
        })
    }

    #[test]
    fn an_invitation_is_read_with_its_guests_and_the_users_answer() {
        let event = microsoft().read("cal", &invited()).unwrap();
        assert_eq!(event.answer, Some(Answer::Maybe));
        assert!(!event.mine && !event.free);
        assert_eq!(event.original, Some(event.start));
        assert_eq!(event.notes, "Numbers\nfirst");
        assert_eq!(
            event.join.as_deref(),
            Some("https://teams.microsoft.com/l/1")
        );
        assert_eq!(event.guests.len(), 1);
        assert_eq!(event.guests[0].name, "");
        assert!(event.guests[0].optional);
        assert_eq!(event.guests[0].answer, Answer::No);
    }

    #[test]
    fn a_whole_day_is_the_day_graph_names() {
        let mut item = invited();
        item["isAllDay"] = json!(true);
        item["start"]["dateTime"] = json!("2026-12-24T00:00:00.0000000");
        item["end"]["dateTime"] = json!("2026-12-25T00:00:00.0000000");
        let event = microsoft().read("cal", &item).unwrap();
        assert_eq!(event.start, When::Day("2026-12-24".parse().unwrap()));
        assert_eq!(event.end, When::Day("2026-12-25".parse().unwrap()));
    }

    #[test]
    fn the_next_pages_are_read_in_utc_too() {
        let server = Server::start(&["graph.microsoft.com"]);
        server.handle(|asked| {
            Some(Reply::json(
                200,
                &if asked.path.contains("skip") {
                    json!({"value": [invited()]})
                } else {
                    json!({"value": [invited()], "@odata.nextLink":
                        "https://graph.microsoft.com/v1.0/me/calendars/c/calendarView?$skip=250"})
                },
            ))
        });
        let (from, to) = (
            "2026-12-01T00:00:00Z".parse().unwrap(),
            "2027-01-01T00:00:00Z".parse().unwrap(),
        );
        assert_eq!(microsoft().events("c", from, to).unwrap().len(), 2);
        for asked in server.log() {
            assert!(
                asked
                    .header("prefer")
                    .unwrap()
                    .contains("outlook.timezone=\"UTC\"")
            );
        }
    }

    fn sent(server: &Server) -> Vec<crate::fetching::serve::Asked> {
        let mut log = server.log();
        log.retain(|asked| asked.method != "GET");
        log
    }

    #[test]
    fn a_change_asks_for_that_alone_in_the_version_just_read() {
        let server = Server::start(&["graph.microsoft.com"]);
        server.handle(|_| Some(Reply::json(200, &invited())));
        let event = microsoft().read("cal", &invited()).unwrap();
        let mut draft = Draft::of(&event);
        microsoft().update(&event, &draft).unwrap();
        assert!(sent(&server).is_empty());
        draft.start = When::At("2026-12-22T09:15:00Z".parse().unwrap());
        microsoft().update(&event, &draft).unwrap();
        let asked = &sent(&server)[0];
        assert_eq!(asked.method, "PATCH");
        assert_eq!(asked.path, "/v1.0/me/events/AAMk%2F1%3D");
        assert_eq!(asked.header("if-match"), Some("W/\"7\""));
        let body = asked.json();
        let fields: Vec<&String> = body.as_object().unwrap().keys().collect();
        assert_eq!(fields, ["end", "isAllDay", "start"]);
    }

    #[test]
    fn a_guest_taken_out_leaves_the_room_and_the_answers() {
        let server = Server::start(&["graph.microsoft.com"]);
        server.handle(|_| Some(Reply::json(200, &invited())));
        let event = microsoft().read("cal", &invited()).unwrap();
        let mut draft = Draft::of(&event);
        draft.guests.clear();
        microsoft().update(&event, &draft).unwrap();
        let mut left = invited()["attendees"].as_array().unwrap().clone();
        left.remove(1);
        assert_eq!(sent(&server)[0].json(), json!({"attendees": left}));
    }

    #[test]
    fn someone_invited_elsewhere_meanwhile_hears_of_nothing() {
        let server = Server::start(&["graph.microsoft.com"]);
        let mut mine = invited();
        mine["isOrganizer"] = json!(true);
        let event = microsoft().read("cal", &mine).unwrap();
        assert!(event.mine);
        let eve = json!({"emailAddress": {"address": "eve@example.com"}, "type": "required"});
        mine["attendees"].as_array_mut().unwrap().push(eve);
        server.handle(move |_| Some(Reply::json(200, &mine)));
        let mut draft = Draft::of(&event);
        draft.title = "Raises".into();
        draft.guests.push(Guest {
            email: "pat@example.com".into(),
            ..Guest::default()
        });
        let changed = microsoft().update(&event, &draft).unwrap_err();
        let deleted = microsoft().delete(&event, Times::This).unwrap_err();
        for refused in [changed, deleted] {
            assert!(refused.is::<crate::calendar::Changed>());
        }
        assert!(sent(&server).is_empty());
    }

    #[test]
    fn a_meeting_is_deleted_as_it_was_just_read_and_never_when_it_cannot_be() {
        let mut mine = invited();
        mine["isOrganizer"] = json!(true);
        let event = microsoft().read("cal", &mine).unwrap();
        let mut unreadable = mine.clone();
        unreadable["start"] = json!(null);
        let mut called_off = mine.clone();
        called_off["isCancelled"] = json!(true);
        for (now, is_done, asked) in [
            (mine, true, 1),
            (unreadable, false, 0),
            (called_off, true, 0),
        ] {
            let server = Server::start(&["graph.microsoft.com"]);
            server.handle(move |_| Some(Reply::json(200, &now)));
            let deleted = microsoft().delete(&event, Times::This);
            assert_eq!(deleted.is_ok(), is_done);
            let sent = sent(&server);
            assert_eq!(sent.len(), asked);
            let version = Some("W/\"7\"");
            assert!(sent.iter().all(|asked| asked.header("if-match") == version));
        }
    }

    #[test]
    fn the_notes_of_an_online_meeting_are_left_alone() {
        let server = Server::start(&["graph.microsoft.com"]);
        let mut item = invited();
        item["isOnlineMeeting"] = json!(true);
        server.handle(move |_| Some(Reply::json(200, &item)));
        let event = microsoft().read("cal", &invited()).unwrap();
        let mut draft = Draft::of(&event);
        draft.notes = "Mine".into();
        let refused = microsoft().update(&event, &draft).unwrap_err();
        assert!(refused.is::<NotAllowed>());
        assert!(sent(&server).is_empty());
    }

    #[test]
    fn an_event_asked_for_twice_carries_one_name() {
        let server = Server::start(&["graph.microsoft.com"]);
        server.handle(|_| Some(Reply::status(504)));
        let mut draft = Draft::of(&microsoft().read("cal", &invited()).unwrap());
        draft.key = "0a1b2c3d".into();
        let lost = microsoft().create("cal", &draft).unwrap_err();
        assert!(lost.is::<Unsure>());
        let names: Vec<Value> = server
            .log()
            .iter()
            .map(|asked| asked.json()["transactionId"].clone())
            .collect();
        assert_eq!(names, ["0a1b2c3d", "0a1b2c3d"]);
    }

    #[test]
    fn an_answer_whose_reply_got_lost_is_looked_at_and_not_sent_again() {
        let server = Server::start(&["graph.microsoft.com"]);
        server.handle(|asked| {
            Some(match asked.method.as_str() {
                "POST" => Reply::status(504),
                _ => Reply::json(200, &invited()),
            })
        });
        let event = microsoft().read("cal", &invited()).unwrap();
        microsoft()
            .answer(&event, Answer::Maybe, Times::This)
            .unwrap();
        let refused = microsoft().answer(&event, Answer::No, Times::This);
        assert!(refused.is_err());
        assert_eq!(sent(&server).len(), 2);
    }

    #[test]
    fn whether_a_series_was_answered_is_asked_of_the_series() {
        let server = Server::start(&["graph.microsoft.com"]);
        server.handle(|asked| {
            let mut item = invited();
            if asked.path.contains("master") {
                item["responseStatus"] = json!({"response": "none"});
            }
            Some(match asked.method.as_str() {
                "POST" => Reply::status(504),
                _ => Reply::json(200, &item),
            })
        });
        let mut event = microsoft().read("cal", &invited()).unwrap();
        event.series = Some("master".into());
        let told = microsoft().answer(&event, Answer::Maybe, Times::All);
        assert!(told.unwrap_err().is::<Unsure>());
    }

    #[test]
    fn an_answer_reaches_the_organizer() {
        let server = Server::start(&["graph.microsoft.com"]);
        server.handle(|_| Some(Reply::status(202)));
        let event = microsoft().read("cal", &invited()).unwrap();
        for (answer, action) in [
            (Answer::Yes, "accept"),
            (Answer::Maybe, "tentativelyAccept"),
            (Answer::No, "decline"),
        ] {
            microsoft().answer(&event, answer, Times::This).unwrap();
            let asked = server.log().pop().unwrap();
            assert!(asked.path.ends_with(action), "{}", asked.path);
            assert_eq!(asked.json()["sendResponse"], true);
        }
    }

    #[test]
    fn a_repeat_is_graphs_pattern_from_the_first_day() {
        let start = When::Day("2026-12-22".parse().unwrap());
        assert_eq!(pattern(Repeat::Never, start), None);
        let weekly = pattern(Repeat::Weekly, start).unwrap();
        assert_eq!(weekly["pattern"]["daysOfWeek"], json!(["tuesday"]));
        assert_eq!(weekly["range"]["startDate"], "2026-12-22");
        let yearly = pattern(Repeat::Yearly, start).unwrap();
        assert_eq!(yearly["pattern"]["month"], 12);
        assert_eq!(yearly["pattern"]["dayOfMonth"], 22);
    }
}
