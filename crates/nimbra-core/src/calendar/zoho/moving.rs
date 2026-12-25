//! Zoho's own move, between the user's own calendars: it does not take shared ones. What it
//! does to a time of a repeating event that was changed on its own is not documented, so
//! those stay. Zoho has no name of ours for a new event: a copy whose answer got lost is not
//! looked for, as one that only looks the same could be another.

use super::super::moving::{Stays, Ways, is_as_seen, is_blank, is_only_text};
use super::*;

/// The longest place and notes Zoho documents that it takes.
const LONGEST_PLACE: usize = 255;
const LONGEST_NOTES: usize = 10_000;

impl Zoho {
    pub(super) fn ways_of(&self, event: &Event) -> Result<Ways> {
        let (known, _) = self.now(event, None)?;
        is_as_seen(event, &known)?;
        let now = self.alone(event, event.original)?;
        if is_deleted(&now) {
            return Err(Gone.into());
        }
        names_groups(&now)?;
        let invited = now["attendees"].as_array().into_iter().flatten();
        if !known.mine || !self.others(invited.chain(in_groups(&now))).is_empty() {
            return Ok(Ways::none(Stays::Guests));
        }
        if event.series.is_some() || !is_blank(&now["rrule"]) || !is_blank(&now["repeat"]) {
            return Ok(Ways::none(Stays::Repeats));
        }
        Ok(Ways {
            moved: None,
            copied: lost(&now, &known),
        })
    }

    pub(super) fn moved(&self, event: &Event, calendar: &str) -> Result<Event> {
        self.1.forget();
        let answer = self.0.ask(
            "POST",
            &Self::path(&event.calendar, &event.uid),
            &[("destinationcaluid", calendar)],
            &[],
            None,
        );
        let moved = Event {
            calendar: calendar.to_string(),
            ..event.clone()
        };
        match answer {
            // Not asked again: whether it is there now is read.
            Err(error) if error.is::<Unsure>() => match self.now(&moved, None) {
                Ok(_) => Ok(moved),
                Err(_) => Err(Unsure.into()),
            },
            Err(error) => Err(error),
            Ok(answer) => match answer["events"][0]["uid"].as_str() {
                Some(uid) => Ok(Event {
                    id: uid.to_string(),
                    uid: uid.to_string(),
                    ..moved
                }),
                None => Err(Unsure.into()),
            },
        }
    }

    pub(super) fn copied(&self, event: &Event, calendar: &str, draft: &Draft) -> Result<Event> {
        if draft.place.chars().count() > LONGEST_PLACE
            || draft.notes.chars().count() > LONGEST_NOTES
        {
            return Err(NotAllowed.into());
        }
        let mut data = made(draft);
        if event.free {
            data["transparency"] = json!(1);
        }
        let path = format!("/calendars/{}/events", segment(calendar));
        let answer = self.change("POST", &path, &data)?;
        self.changed(calendar, &answer).map_err(|_| Unsure.into())
    }
}

/// What a copy of `item` would not have. Files and a colour that Zoho says nothing of count
/// as there.
fn lost(item: &Value, known: &Event) -> Option<Stays> {
    let is_met = !matches!(item["conference"].as_str(), None | Some("" | "none"))
        || !is_blank(&item["conference_data"])
        || !is_blank(&item["app_data"])
        || !is_blank(&item["conf_data"]);
    let is_text = text(&item["description"]) == known.notes
        && item["richtext_description"]
            .as_str()
            .is_none_or(|html| is_only_text(html, !known.notes.is_empty()));
    let is_one = match item["reminders"].as_array().map(Vec::as_slice) {
        None | Some([]) => true,
        // After its start, it cannot be told from one before.
        Some([one]) => {
            matches!(one["action"].as_str(), Some("popup" | "notification"))
                && number(&one["minutes"]).is_some_and(|minutes| minutes <= 0)
        }
        Some(_) => false,
    };
    let is_kept = is_one
        && is_blank(&item["url"])
        && is_blank(&item["isprivate"])
        && matches!(item["etype"].as_str(), None | Some("EVENT"))
        && text(&item["title"]) == known.title
        && text(&item["location"]) == known.place
        && item["dateandtime"]["timezone"]
            .as_str()
            .is_none_or(|there| there == zone());
    if item["has_attachment"] != false || !is_blank(&item["attach"]) {
        Some(Stays::Files)
    } else if item["color"].is_null() || !is_blank(&item["color"]) {
        Some(Stays::Color)
    } else if is_met {
        Some(Stays::Video)
    } else if !is_text {
        Some(Stays::Notes)
    } else if !is_kept {
        Some(Stays::Details)
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
