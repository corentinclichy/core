//! An event put on another calendar of the server: its file goes there whole, with every time
//! of a series and all that other apps keep in it.

use anyhow::Result;

use super::super::Changed;
use super::super::moving::{Halfway, Stays, Ways, is_as_seen};
use super::*;

impl CalDav {
    pub(super) fn ways_of(&self, event: &Event) -> Result<Ways> {
        let home = self.home()?;
        let id = Times::This.id_of(event)?;
        let (path, at) = place_of(id)?;
        let file = self.file(&home, &event.calendar, path)?;
        let reader = self.reader(&home, &event.calendar);
        let known = reader.find(&file, id)?;
        is_as_seen(event, &known)?;
        let is_other = |line: &Line| !reader.is_own(&person(line).email);
        let events = file.calendar.children("VEVENT");
        let mut guests = events.flat_map(|event| event.all("ATTENDEE"));
        if !known.mine || guests.any(is_other) {
            return Ok(Ways::none(Stays::Guests));
        }
        Ok(match file.whole() {
            // One time of a series that is not there.
            None => Ways::none(Stays::Kind),
            Some(_) if at.is_some() => Ways {
                moved: None,
                copied: Some(Stays::Repeats),
            },
            Some(_) if file.repeats() => return Err(Changed.into()),
            Some(whole) => Ways {
                moved: None,
                copied: lost(whole, &known),
            },
        })
    }

    pub(super) fn moved(&self, event: &Event, calendar: &str) -> Result<Event> {
        let home = self.home()?;
        let (path, _) = place_of(&event.id)?;
        let file = self.file(&home, &event.calendar, path)?;
        let name = path.rsplit('/').next().unwrap_or_default();
        let there = format!("{}/{name}", calendar.trim_end_matches('/'));
        let to = home.dav.url(&there).ok_or(NotAllowed)?;
        let mut headers = vec![("Destination", to.as_str()), ("Overwrite", "F")];
        headers.extend(file.etag.as_deref().map(|etag| ("If-Match", etag)));
        let answer = home.dav.ask("MOVE", path, &headers, None).map(drop);
        self.scanned.forget();
        let moved = Event {
            id: event.id.replacen(path, &there, 1),
            series: event.series.as_ref().map(|_| there.clone()),
            calendar: calendar.to_string(),
            ..event.clone()
        };
        let is_there = || self.file(&home, calendar, &there).map(drop);
        let is_refused = match answer {
            // Some refuse as a server that has a problem does, when they know themselves by
            // another name than the user does. Still here and not there, it was not moved.
            Err(error) if error.is::<Unsure>() => match is_there() {
                Ok(()) => false,
                Err(gone) if gone.is::<Gone>() => {
                    let here = self
                        .file(&home, &event.calendar, path)
                        .map_err(|_| Unsure)?;
                    if here.etag != file.etag || here.etag.is_none() {
                        return Err(Unsure.into());
                    }
                    true
                }
                Err(_) => return Err(Unsure.into()),
            },
            Err(error) if error.is::<NotAllowed>() => true,
            answer => {
                answer?;
                false
            }
        };
        if is_refused {
            // Not every server moves: the same file is put there, then taken from here.
            let version = [("If-None-Match", "*")];
            let text = file.calendar.write();
            let body = Some((CALENDAR, text.as_str()));
            home.dav.ask("PUT", &there, &version, body)?;
            is_there().map_err(|_| Unsure)?;
            self.drop_file(&home, &event.calendar, &file)
                .map_err(|_| Halfway::Both(moved.clone().into()))?;
        }
        // It is there: read when it can be.
        let now = self.file(&home, calendar, &there).ok();
        let now = now.and_then(|file| self.reader(&home, calendar).find(&file, &moved.id).ok());
        Ok(now.unwrap_or(moved))
    }
}

/// What a copy of `event` would not have. Anything it says that is not known here counts,
/// but for what apps write for themselves.
fn lost(event: &Component, known: &Event) -> Option<Stays> {
    let is_alarm = |inside: &Component| inside.name == "VALARM";
    let alarms: Vec<&Component> = event.inside.iter().filter(|one| is_alarm(one)).collect();
    if alarms.len() > 1 || event.inside.len() > alarms.len() {
        return Some(Stays::Details);
    }
    if !alarms.is_empty() && known.reminder.is_none() {
        return Some(Stays::Details);
    }
    event.lines.iter().find_map(|line| {
        let (is_kept, or) = match line.name.as_str() {
            "ATTACH" => (false, Stays::Files),
            "CONFERENCE" | "X-GOOGLE-CONFERENCE" => (false, Stays::Video),
            "DESCRIPTION" => {
                let is_whole = change::notes_are_text(event) && line.said().trim() == known.notes;
                (is_whole, Stays::Notes)
            }
            "X-ALT-DESC" | "STYLED-DESCRIPTION" => (false, Stays::Notes),
            "COLOR" => (false, Stays::Color),
            "STATUS" => (line.value.eq_ignore_ascii_case("CONFIRMED"), Stays::Details),
            "SUMMARY" => (line.said().trim() == known.title, Stays::Details),
            "LOCATION" => (line.said().trim() == known.place, Stays::Details),
            "UID" | "DTSTAMP" | "CREATED" | "LAST-MODIFIED" | "SEQUENCE" | "DTSTART" | "DTEND"
            | "DURATION" | "TRANSP" | "CLASS" | "ORGANIZER" | "ATTENDEE" => (true, Stays::Details),
            name => (
                name.starts_with("X-") || line.value.trim().is_empty(),
                Stays::Details,
            ),
        };
        (!is_kept).then_some(or)
    })
}
