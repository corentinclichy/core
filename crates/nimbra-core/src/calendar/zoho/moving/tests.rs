use super::*;
use crate::calendar::Service;
use crate::calendar::api::for_tests;
use crate::fetching::serve::{Asked, Reply, Server};

fn zoho() -> Zoho {
    Zoho(for_tests(Service::Zoho), Default::default())
}

fn alone() -> Value {
    json!({
        "uid": "05bc@zoho.com", "title": "Dentist", "location": "Dr. Zupan",
        "role": "organizer", "organizer": "ana@example.com", "etype": "EVENT",
        "description": "", "isallday": false, "isprivate": false, "transparency": 0,
        "has_attachment": false, "color": "", "etag": "15",
        "reminders": [{"minutes": "-10", "action": "popup"}],
        "dateandtime": {
            "timezone": zone(),
            "start": "20261222T090000Z", "end": "20261222T100000Z",
        },
    })
}

fn seen(item: &Value) -> Event {
    zoho().read("old", item).unwrap()
}

fn serve(answer: impl Fn(&Asked) -> Reply + Send + 'static) -> Server {
    let server = Server::start(&["calendar.zoho.com"]);
    server.handle(move |asked| Some(answer(asked)));
    server
}

fn posts(server: &Server) -> Vec<Asked> {
    let mut log = server.log();
    log.retain(|asked| asked.method == "POST");
    log
}

#[test]
fn what_a_copy_would_lose_is_named_and_the_move_keeps_it() {
    let ways = |field: &str, value: Value| {
        let mut item = alone();
        item[field] = value;
        let event = seen(&item);
        let _server = serve(move |_| Reply::json(200, &json!({"events": [item]})));
        zoho().ways_of(&event).unwrap()
    };
    let nothing = Ways {
        moved: None,
        copied: None,
    };
    assert_eq!(ways("transparency", json!(1)), nothing);
    assert_eq!(
        ways("richtext_description", json!("<div><br></div>")),
        nothing
    );
    for (field, value, lost) in [
        ("has_attachment", json!(true), Stays::Files),
        ("has_attachment", Value::Null, Stays::Files),
        ("color", json!("#E574B0"), Stays::Color),
        ("conference", json!("zmeeting"), Stays::Video),
        (
            "richtext_description",
            json!("<ul><li>a</li></ul>"),
            Stays::Notes,
        ),
        ("url", json!("https://example.com"), Stays::Details),
        ("isprivate", json!(true), Stays::Details),
        (
            "reminders",
            json!([{"minutes": "-10", "action": "email"}]),
            Stays::Details,
        ),
    ] {
        let ways = ways(field, value);
        assert_eq!((ways.moved, ways.copied), (None, Some(lost)), "{field}");
    }
    let rule = json!("FREQ=DAILY;INTERVAL=1");
    assert_eq!(ways("rrule", rule), Ways::none(Stays::Repeats));
}

#[test]
fn an_event_is_moved_by_zoho_once() {
    let event = seen(&alone());
    let server = serve(|_| Reply::json(200, &json!({"events": [alone()]})));
    let moved = zoho().moved(&event, "new").unwrap();
    assert_eq!(
        (moved.calendar.as_str(), moved.id.as_str()),
        ("new", "05bc@zoho.com")
    );
    let asked = &posts(&server)[0];
    assert_eq!(
        asked.path,
        "/api/v1/calendars/old/events/05bc%40zoho.com?destinationcaluid=new"
    );
    // Its answer lost, it is looked for where it was to go.
    for is_there in [true, false] {
        let server = serve(move |asked| match asked.method.as_str() {
            "POST" => Reply::status(502),
            _ if is_there => Reply::json(200, &json!({"events": [alone()]})),
            _ => Reply::json(200, &json!({"events": []})),
        });
        match zoho().moved(&event, "new") {
            Ok(_) => assert!(is_there),
            Err(error) => assert!(!is_there && error.is::<Unsure>()),
        }
        assert_eq!(posts(&server).len(), 1);
        assert!(server.log()[1].path.contains("/calendars/new/events"));
    }
}

#[test]
fn a_copy_whose_answer_got_lost_is_not_taken_for_one_that_looks_the_same() {
    let event = seen(&alone());
    let draft = Draft {
        key: "0a1b".into(),
        ..Draft::of(&event)
    };
    let server = serve(|asked| match asked.method.as_str() {
        "POST" => Reply::status(502),
        _ => Reply::json(200, &json!({"events": [alone()]})),
    });
    let error = zoho().copied(&event, "new", &draft).unwrap_err();
    assert!(error.is::<Unsure>());
    assert_eq!(server.requests(), 1);
    // Longer than Zoho takes, it would be cut.
    let long = Draft {
        notes: "a".repeat(LONGEST_NOTES + 1),
        ..draft
    };
    assert!(
        zoho()
            .copied(&event, "new", &long)
            .unwrap_err()
            .is::<NotAllowed>()
    );
    assert_eq!(server.requests(), 1);
}
