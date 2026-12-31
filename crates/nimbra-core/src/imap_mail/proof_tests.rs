//! Reading the proof of mail indexed before it was kept (`reprove`), against the scripted
//! server (`dove`): from the folders senders are learnt from, and never in the way of new
//! mail.

use super::dove::{Does, Dove, DoveRunning, Setup};
use super::exchange_tests::Mail;
use super::*;

fn mail(uid: u32) -> Mail {
    let (from, to) = ("Bea <bea@example.org>", "ana@example.com");
    Mail::new(uid, true, from, to, "Plans", "?")
}

/// Every folder looked at, as the feed does it.
fn look(client: &Client) -> Result<()> {
    client.with(false, |connection| {
        for folder in client.folders(connection)? {
            client.sync_folder(connection, &folder)?;
        }
        Ok(())
    })
}

/// An account whose folders were indexed by a version that kept no proof.
fn kept_before() -> (DoveRunning, Client) {
    let folders = ["INBOX", "Work", "Sent", "Drafts", "Trash", "Junk"];
    let mail = (folders.iter().zip(1..))
        .map(|(folder, n)| (*folder, vec![mail(n), mail(n + 10)]))
        .collect();
    let dove = Dove::start(Setup::default(), mail);
    let client = dove.client();
    look(&client).unwrap();
    for known in client.state.lock().unwrap().folders.values_mut() {
        let uids: Vec<u32> = known.messages.keys().copied().collect();
        for uid in uids {
            known.messages.get_mut(&uid).unwrap().proof = None;
        }
    }
    (dove, client)
}

/// The folders whose older mail was asked for its proof, sorted.
fn asked(dove: &Dove) -> Vec<String> {
    let mut folders: Vec<String> = (dove.log().into_iter())
        .filter(|asked| asked.command.contains(PROOF_FETCH))
        .filter_map(|asked| asked.folder)
        .collect();
    folders.sort();
    folders
}

/// Whether each message indexed of the inbox has its proof read, by UID.
fn inbox(client: &Client) -> Vec<(u32, bool)> {
    let state = client.state.lock().unwrap();
    let messages = &state.folders["INBOX"].messages;
    (messages.iter())
        .map(|(uid, entry)| (*uid, entry.proof.is_some()))
        .collect()
}

#[test]
fn older_mail_is_read_once_and_only_where_senders_are_learnt_from() {
    let (dove, client) = kept_before();
    assert_eq!(inbox(&client), [(1, false), (11, false)]);
    look(&client).unwrap();
    assert_eq!(asked(&dove), ["INBOX", "Work"]);
    assert_eq!(inbox(&client), [(1, true), (11, true)]);
    look(&client).unwrap();
    assert_eq!(asked(&dove), ["INBOX", "Work"], "read again");
}

#[test]
fn new_mail_is_kept_when_reading_older_mail_is_cut_short() {
    let (dove, client) = kept_before();
    let mut folders = dove.folders.lock().unwrap();
    folders.get_mut("INBOX").unwrap().push(mail(21));
    drop(folders);
    dove.rule(PROOF_FETCH, 1, Does::DropBefore);
    client
        .with(false, |connection| {
            let folders = client.folders(connection)?;
            let inbox = folders.iter().find(|f| f.role == Role::Inbox).unwrap();
            client.sync_folder(connection, inbox)
        })
        .unwrap();
    assert_eq!(inbox(&client), [(1, false), (11, false), (21, true)]);
    // The next looks go on with it, on a new connection.
    let _ = look(&client);
    look(&client).unwrap();
    assert_eq!(inbox(&client), [(1, true), (11, true), (21, true)]);
}
