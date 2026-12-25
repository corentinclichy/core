//! Google's own move (`events.move`). It changes the organizer to the calendar the event goes
//! to, takes a repeating event whole, and only events of the ordinary kind.

use super::super::Changed;
use super::super::moving::{Stays, Ways, is_as_seen, is_blank};
use super::*;

impl Google {
    pub(super) fn ways_of(&self, event: &Event) -> Result<Ways> {
        let id = Times::This.id_of(event)?;
        let now = self.0.get(&Self::event_path(&event.calendar, id), &[])?;
        let known = self.again(event, &now)?;
        is_as_seen(event, &known)?;
        if !known.mine || has_others(&now) {
            return Ok(Ways::none(Stays::Guests));
        }
        if !is_ordinary(&now) {
            return Ok(Ways::none(Stays::Kind));
        }
        if event.series.is_none() {
            return Ok(Ways {
                moved: None,
                copied: lost(&now, &known),
            });
        }
        Ok(Ways {
            moved: self.keeps_series(event)?,
            copied: Some(Stays::Repeats),
        })
    }

    /// What keeps a repeating event where it is: any of its times can have guests of its own.
    fn keeps_series(&self, event: &Event) -> Result<Option<Stays>> {
        let answer = self.0.get(
            &format!("/calendars/{}/events", segment(&event.calendar)),
            &[("iCalUID", event.uid.as_str()), ("maxResults", "2500")],
        )?;
        let all = answer["items"].as_array().cloned().unwrap_or_default();
        let id = Times::All.id_of(event)?;
        if !all.iter().any(|item| item["id"] == id) || !answer["nextPageToken"].is_null() {
            return Ok(Some(Stays::Repeats));
        }
        Ok(if all.iter().any(has_others) {
            Some(Stays::Guests)
        } else if !all.iter().all(is_ordinary) {
            Some(Stays::Kind)
        } else {
            None
        })
    }

    pub(super) fn moved(&self, event: &Event, calendar: &str) -> Result<Event> {
        let id = Times::All.id_of(event)?;
        // It has no guests: there is nobody to tell.
        let answer = self.0.ask(
            "POST",
            &format!("{}/move", Self::event_path(&event.calendar, id)),
            &[("destination", calendar), ("sendUpdates", "none")],
            &[],
            None,
        );
        let now = match answer {
            // Not asked again: it would not be found where it was. It has the same id where
            // it is now.
            Err(error) if error.is::<Unsure>() => {
                let there = self.0.get(&Self::event_path(calendar, id), &[]);
                there
                    .ok()
                    .filter(|now| now["id"] == id && now["status"] != "cancelled")
                    .ok_or(Unsure)?
            }
            answer => answer?,
        };
        let now = now["id"].as_str().unwrap_or(id);
        Ok(Event {
            id: event.id.replacen(id, now, 1),
            series: event.series.as_ref().map(|_| now.to_string()),
            calendar: calendar.to_string(),
            ..event.clone()
        })
    }

    pub(super) fn copied(&self, event: &Event, calendar: &str, draft: &Draft) -> Result<Event> {
        let mut body = self.made(calendar, draft);
        if event.free {
            body["transparency"] = json!("transparent");
        }
        let ask = || {
            self.0.ask(
                "POST",
                &format!("/calendars/{}/events", segment(calendar)),
                &[("sendUpdates", "all")],
                &[],
                Some(&body),
            )
        };
        let is_lost = |error: &anyhow::Error| error.is::<Unsure>() || error.is::<Changed>();
        let answer = match ask() {
            // Asked twice by the same id, it is made once. It is looked for by that id alone.
            Err(error) if is_lost(&error) => match ask() {
                Err(_) => self
                    .0
                    .get(&Self::event_path(calendar, &draft.key), &[])
                    .map_err(|_| Unsure)?,
                answer => answer?,
            },
            answer => answer?,
        };
        self.readable(calendar, &answer).map_err(|_| Unsure.into())
    }
}

/// Someone besides the user is in it, or a room, or Google does not say who is.
fn has_others(item: &Value) -> bool {
    let mut guests = item["attendees"].as_array().into_iter().flatten();
    item["attendeesOmitted"] == true || guests.any(|guest| guest["self"] != true)
}

fn is_ordinary(item: &Value) -> bool {
    matches!(item["eventType"].as_str(), None | Some("default"))
}

/// What a copy of `item` would not have. Anything Google says that is not known here counts.
fn lost(item: &Value, known: &Event) -> Option<Stays> {
    let is_here = |time: &Value| is_blank(&time["timeZone"]) || time["timeZone"] == zone();
    let fields = item.as_object()?.iter();
    fields
        .filter(|(_, value)| !is_blank(value))
        .find_map(|(name, value)| {
            let (is_kept, or) = match name.as_str() {
                "kind" | "etag" | "id" | "htmlLink" | "created" | "updated" | "creator"
                | "organizer" | "iCalUID" | "sequence" | "eventType" | "attendees" => return None,
                "attachments" => (false, Stays::Files),
                // The copy is given it too, or it is kept beside one that cannot have it.
                "colorId" => (known.color.is_some(), Stays::Color),
                "eventLabelId" => (false, Stays::Color),
                "conferenceData" | "hangoutLink" => (false, Stays::Video),
                "description" => (text(value) == known.notes, Stays::Notes),
                "summary" => (text(value) == known.title, Stays::Details),
                "location" => (text(value) == known.place, Stays::Details),
                "status" => (value == "confirmed", Stays::Details),
                "visibility" => (value == "default", Stays::Details),
                "transparency" => (value == "opaque" || known.free, Stays::Details),
                "start" | "end" => (is_here(value), Stays::Details),
                "reminders" => (is_one_popup(&value["overrides"]), Stays::Details),
                _ => (false, Stays::Details),
            };
            (!is_kept).then_some(or)
        })
}

fn is_one_popup(reminders: &Value) -> bool {
    match reminders.as_array().map(Vec::as_slice) {
        None | Some([]) => true,
        Some([one]) => one["method"] == "popup",
        Some(_) => false,
    }
}

#[cfg(test)]
mod tests;
