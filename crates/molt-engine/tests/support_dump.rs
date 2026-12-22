// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! `Command::SupportDump` against a log directory in a tempdir.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use molt_core::{Command, GroupConfig, Reply, SessionView};
use molt_engine::support_dump::{write, Dump};

const DAY: u64 = 86_400;
/// 2026-11-12T10:00:00Z
const NOW: u64 = 1_794_477_600;

const STATE: [&str; 6] =
    ["status", "read_chain", "read_members", "branch_status", "list_proposals", "read_session"];

fn log(dir: &Path, date: &str, text: &str) {
    std::fs::write(dir.join(format!("moltd.{date}.log")), text).expect("write");
}

fn day(secs: u64) -> String {
    chrono::DateTime::from_timestamp(i64::try_from(secs).expect("fits"), 0)
        .expect("a time")
        .format("%Y-%m-%d")
        .to_string()
}

/// Every file of the archive, without its one top directory.
fn unpack(path: &str) -> BTreeMap<String, Vec<u8>> {
    let file = std::fs::File::open(path).expect("the archive");
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let mut files = BTreeMap::new();
    for entry in archive.entries().expect("entries") {
        let mut entry = entry.expect("entry");
        let full = entry.path().expect("path").to_string_lossy().into_owned();
        let (top, name) = full.split_once('/').expect("one top directory");
        assert!(path.ends_with(&format!("{top}.tar.gz")), "{top} in {path}");
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).expect("read");
        files.insert(name.to_string(), bytes);
    }
    files
}

fn names(files: &BTreeMap<String, Vec<u8>>, prefix: &str) -> Vec<String> {
    files.keys().filter_map(|n| n.strip_prefix(prefix)).map(str::to_string).collect()
}

fn json(files: &BTreeMap<String, Vec<u8>>, name: &str) -> serde_json::Value {
    serde_json::from_slice(files.get(name).unwrap_or_else(|| panic!("no {name}"))).expect("json")
}

fn plan(dir: &Path, log_dir: Option<&Path>, days: usize) -> Dump {
    Dump {
        dir: dir.to_path_buf(),
        log_dir: log_dir.map(Path::to_path_buf),
        days,
        now: NOW,
        member: "a".to_string(),
        state: vec![("status", b"{}".to_vec())],
        shared: None,
    }
}

async fn dump(w: &molt_engine::WalletHandle, days: usize) -> (String, u64, Vec<String>) {
    match w.execute(Command::SupportDump { days, share: false }).await {
        Ok(Reply::SupportDump { path, bytes, logs, shared: None, .. }) => (path, bytes, logs),
        other => panic!("expected a dump, got {other:?}"),
    }
}

#[tokio::test]
async fn a_dump_holds_every_state_read_and_the_log_of_the_asked_days() {
    let dir = tempfile::tempdir().expect("tempdir");
    let now = molt_storage::now_secs();
    let (today, yesterday, old) = (day(now), day(now - DAY), day(now - 3 * DAY));
    log(dir.path(), &today, "today\n");
    log(dir.path(), &yesterday, "yesterday\n");
    log(dir.path(), &old, "old\n");
    std::fs::write(dir.path().join(format!("other.{today}.log")), "foreign\n").expect("write");
    let session = SessionView { log_dir: dir.path().display().to_string(), ..SessionView::default() };
    let w = molt_engine::spawn(GroupConfig::demo(), session);

    let (path, bytes, logs) = dump(&w, 2).await;
    assert_eq!(Path::new(&path).parent(), Some(dir.path()), "beside the daily files");
    assert_eq!(bytes, std::fs::metadata(&path).expect("stat").len());
    let wanted = [format!("moltd.{yesterday}.log"), format!("moltd.{today}.log")];
    assert_eq!(logs, wanted);

    let files = unpack(&path);
    assert_eq!(names(&files, "log/"), wanted);
    assert_eq!(files[&format!("log/moltd.{today}.log")], b"today\n");
    for name in STATE {
        assert!(json(&files, &format!("{name}.json")).is_object(), "{name}");
    }
    assert_eq!(json(&files, "status.json")["reply"], "status");
    assert_eq!(json(&files, "read_session.json")["reply"], "session");
    assert_eq!(json(&files, "list_proposals.json")["next_cursor"], serde_json::Value::Null);

    let info = json(&files, "INFO.json");
    assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(info["member"], GroupConfig::demo().member.as_str());
    assert!(info["created"].as_str().is_some_and(|c| c.starts_with(&today) && c.ends_with('Z')), "{info}");
    let listed: Vec<&str> = info["files"].as_array().expect("files").iter().filter_map(|f| f.as_str()).collect();
    let mut held: Vec<&str> = files.keys().map(String::as_str).collect();
    held.sort_unstable();
    let mut listed_sorted = listed.clone();
    listed_sorted.sort_unstable();
    assert_eq!(listed_sorted, held);

    // the dump is neither read back as a log nor swept into the next dump
    let Ok(Reply::Log { path: newest, .. }) =
        w.execute(Command::ReadLog { lines: 5, level: molt_core::LogFilter::All }).await
    else {
        panic!("read")
    };
    assert!(newest.ends_with(&format!("moltd.{today}.log")), "{newest}");
}

#[cfg(unix)]
#[test]
fn the_archive_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let made = dir.path().join("logs").join("node");
    let out = write(&plan(&made, None, 2)).expect("written");
    let mode = |p: &Path| std::fs::metadata(p).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode(Path::new(&out.path)), 0o600);
    assert_eq!(mode(&made), 0o700);
}

#[test]
fn the_days_clamp_to_what_the_node_keeps_and_the_newest_file_always_rides() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dates: Vec<String> = (0..10).map(|back| day(NOW - back * DAY)).collect();
    for d in &dates {
        log(dir.path(), d, d);
    }
    let held = |days| {
        let out = write(&plan(dir.path(), Some(dir.path()), days)).expect("written");
        let files = unpack(&out.path);
        assert_eq!(names(&files, "log/"), out.logs);
        std::fs::remove_file(&out.path).expect("removed");
        out.logs.len()
    };
    assert_eq!(held(2), 2);
    assert_eq!(held(usize::MAX), molt_core::SUPPORT_DUMP_MAX_DAYS);
    assert_eq!(held(0), 1);

    // a node that was off: nothing in the window, the newest file still rides
    let quiet = tempfile::tempdir().expect("tempdir");
    log(quiet.path(), &dates[9], "last words\n");
    let out = write(&plan(quiet.path(), Some(quiet.path()), 2)).expect("written");
    assert_eq!(out.logs, [format!("moltd.{}.log", dates[9])]);
}

#[tokio::test]
async fn without_a_log_file_the_state_is_dumped_beside_the_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("node-a.toml");
    let session = SessionView { config_path: config.display().to_string(), ..SessionView::default() };
    let w = molt_engine::spawn(GroupConfig::demo(), session);

    let (path, _, logs) = dump(&w, 2).await;
    assert!(logs.is_empty(), "the reply says the log is missing");
    assert_eq!(Path::new(&path).parent(), Some(molt_config::log_dir(&config).as_path()));
    let files = unpack(&path);
    assert!(names(&files, "log/").is_empty());
    assert_eq!(files.len(), STATE.len() + 1);
    assert_eq!(json(&files, "INFO.json")["logs"], serde_json::json!([]));

    // nowhere to write: an error naming the missing piece, not a dump in
    // some guessed place
    let bare = molt_engine::spawn(GroupConfig::demo(), SessionView::default());
    let err = bare.execute(Command::SupportDump { days: 2, share: true }).await.expect_err("refused");
    assert_eq!(err.to_string(), "engine: support dump: no config file");
}

/// The dump is handed to someone else: no stored secret and no recovery
/// phrase is in any of its files.
#[tokio::test]
async fn no_stored_secret_and_no_recovery_phrase_is_in_any_file() {
    let secrets = ["SEAT-TOKEN-SECRET", "READ-TOKEN-SECRET", "S3-KEY-SECRET", "daemon:LOGIN-SECRET"];
    let phrases = ["founder phrase abandon ability", "joiner phrase absent absorb"];
    // an invite link admits its bearer to another republic
    let links = ["molt://invite/SEAT-LINK-SECRET", "molt://invite/JOIN-LINK-SECRET", "molt://recover/NOTICE-LINK-SECRET"];
    let dir = tempfile::tempdir().expect("tempdir");
    log(dir.path(), &day(molt_storage::now_secs()), "a line\n");
    let mut session = SessionView { log_dir: dir.path().display().to_string(), ..SessionView::default() };
    session.settings.mcp_token = secrets[0].to_string();
    session.settings.mcp_read_token = secrets[1].to_string();
    session.settings.s3_secret_key = secrets[2].to_string();
    session.settings.wallet_daemon_login = secrets[3].to_string();
    session.create.seed = phrases[0].to_string();
    session.join.seed = phrases[1].to_string();
    session.create.seats = vec![molt_core::RitualSeatView { link: links[0].to_string(), ..Default::default() }];
    session.join.invite = links[1].to_string();
    session.notice = links[2].to_string();
    let w = molt_engine::spawn(GroupConfig::demo(), session);

    let (path, _, _) = dump(&w, 2).await;
    let files = unpack(&path);
    assert_eq!(files.len(), STATE.len() + 2);
    for (name, bytes) in &files {
        let text = String::from_utf8_lossy(bytes);
        for s in secrets.iter().chain(&phrases).chain(&links) {
            assert!(!text.contains(s), "{s} is in {name}");
        }
    }
    // the seat itself still reads its ritual phrase
    let Ok(Reply::Session(sv)) = w.execute(Command::ReadSession).await else { panic!("read") };
    assert_eq!(sv.create.seed, phrases[0]);
}

/// Ask for a shared dump: the archive, the share's id and why it failed.
async fn shared_dump(w: &molt_engine::WalletHandle) -> (String, Option<molt_core::MessageId>, String) {
    match w.execute(Command::SupportDump { days: 2, share: true }).await {
        Ok(Reply::SupportDump { path, shared, share_error, .. }) => (path, shared, share_error),
        other => panic!("expected a dump, got {other:?}"),
    }
}

fn open_session(dir: &Path) -> SessionView {
    SessionView {
        log_dir: dir.display().to_string(),
        active_workspace: "w".to_string(),
        ..SessionView::default()
    }
}

/// **A shared dump posts THAT archive into the group chat**, under the id
/// the reply names.
#[tokio::test]
async fn a_shared_dump_posts_the_archive_into_the_group_chat() {
    let dir = tempfile::tempdir().expect("tempdir");
    let w = molt_engine::spawn(GroupConfig::demo(), open_session(dir.path()));
    let mut events = w.subscribe();
    let (path, shared, error) = shared_dump(&w).await;
    assert_eq!(error, "");
    let id = shared.expect("the share's id");
    let name = Path::new(&path).file_name().expect("a name").to_string_lossy().into_owned();
    let posted = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if let Ok(molt_core::Event::Chat { id: got, body, channel, .. }) = events.recv().await {
                if got == id {
                    return (body, channel);
                }
            }
        }
    })
    .await
    .expect("the share posts");
    assert_eq!(posted, (format!("\u{1f4ce} {name}"), molt_core::ChannelRef::Group));
}

/// **A share that cannot start leaves the dump** and says why, compactly.
#[tokio::test]
async fn a_refused_share_keeps_the_dump_and_says_why() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut session = open_session(dir.path());
    session.settings.file_cap_bytes = Some(0);
    let w = molt_engine::spawn(GroupConfig::demo(), session);
    let (path, shared, error) = shared_dump(&w).await;
    assert!(Path::new(&path).is_file());
    assert_eq!((shared, error.as_str()), (None, "bad payload: file sharing is off (file_cap_bytes = 0)"));

    let closed = molt_engine::spawn(
        GroupConfig::demo(),
        SessionView { log_dir: dir.path().display().to_string(), ..SessionView::default() },
    );
    let (path, shared, error) = shared_dump(&closed).await;
    assert!(Path::new(&path).is_file());
    assert_eq!((shared, error.as_str()), (None, "no open republic"));
}

/// **The newest dumps are kept, older ones go** - and nothing that is not
/// a dump by name.
#[test]
fn a_new_dump_keeps_the_newest_five_and_nothing_else_is_touched() {
    let dir = tempfile::tempdir().expect("tempdir");
    let foreign = [
        "support-dump-notes.tar.gz",
        "support-dump-20200101T000000Z.tar.gz.bak",
        "my-support-dump-20200101T000000Z.tar.gz",
        "moltd.2020-01-01.log",
    ];
    for f in foreign {
        std::fs::write(dir.path().join(f), "keep").expect("write");
    }
    let name = |out: molt_engine::support_dump::Written| Path::new(&out.path).file_name().expect("a name").to_owned();
    let mut written = Vec::new();
    for i in 0..7 {
        let mut p = plan(dir.path(), None, 1);
        p.now = NOW + i * 60;
        written.push(name(write(&p).expect("written")));
    }
    // a clock set back: the new dump stays, the oldest of the rest goes
    let mut back = plan(dir.path(), None, 1);
    back.now = NOW - DAY;
    let back = name(write(&back).expect("written"));

    let mut left: Vec<_> =
        std::fs::read_dir(dir.path()).expect("dir").map(|e| e.expect("entry").file_name()).collect();
    left.sort();
    let mut want: Vec<_> = written[3..].to_vec();
    want.push(back);
    want.extend(foreign.iter().map(std::ffi::OsString::from));
    want.sort();
    assert_eq!(left, want);
}

/// Now, in the stamp format of the log file.
fn stamp() -> String {
    chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
}

/// **A shared dump names the active republic only** and nothing of the
/// host; the local dump stays complete.
#[tokio::test]
async fn a_shared_dump_holds_the_active_republic_and_nothing_of_the_host() {
    let dir = tempfile::tempdir().expect("tempdir");
    let info = |id: &str, name: &str, member: &str| molt_core::WorkspaceInfo {
        id: id.to_string(),
        name: name.to_string(),
        members: vec![molt_core::MemberInfo {
            name: member.to_string(),
            last_seen: 7,
            state: 0,
            sync: String::new(),
        }],
        ..molt_core::WorkspaceInfo::demo_set().remove(0)
    };
    let mut session = open_session(dir.path());
    session.workspaces = vec![info("w", "Active Club", "a"), info("x", "OTHER-CLUB", "OTHER-MEMBER")];
    session.config_path = "/HOST-PATH/node.toml".to_string();
    session.wake_last = "HOST-WAKE-LAST".to_string();
    session.wake_test_stderr = "HOST-WAKE-STDERR".to_string();
    let s = &mut session.settings;
    s.workspace_dir = "/HOST-PATH/workspaces".to_string();
    s.download_dir = "/HOST-PATH/downloads".to_string();
    s.s3_endpoint = "https://HOST-S3.example".to_string();
    s.s3_access_key = "HOST-KEY-ID".to_string();
    s.s3_bucket = "HOST-BUCKET".to_string();
    s.poke_wake_command = "HOST-WAKE-COMMAND".to_string();
    s.wallet_daemon_url = "http://HOST-DAEMON:18081".to_string();
    s.wiki_model_dir = "/HOST-PATH/model".to_string();
    s.wiki_semantic = true;
    let foreign = [
        "OTHER-CLUB", "OTHER-MEMBER", "HOST-PATH", "HOST-WAKE", "HOST-S3", "HOST-KEY-ID", "HOST-BUCKET",
        "HOST-DAEMON", "OTHER-RELAY", "BEFORE-OPEN", "9999",
    ];
    let before = stamp();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let w = molt_engine::spawn(GroupConfig::demo(), session);
    // the open is on record once a command has run
    w.execute(Command::ReadSession).await.expect("read");
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let me = GroupConfig::demo().member;
    let now = stamp();
    let lines = [
        // before this republic was opened: another one's
        format!("{before}  WARN molt_engine::chain::sync: BEFORE-OPEN height=9999"),
        format!("{now}  WARN molt_engine::chain::sync: refused a chain block height=41 hash=\"0123456789abcdef0123\" from={me} rule=\"bad_sig\" error=open /HOST-PATH/x: denied"),
        format!("{now}  INFO molt_engine::net::delivery: tail resent peer=OTHER-MEMBER count=3 relay=wss://OTHER-RELAY.example"),
        format!("{now}  INFO molt_engine::backup: backup uploaded id=\"x\" object=\"molt/OTHER-CLUB\""),
        format!("{now}  INFO moltd: loaded config path=/HOST-PATH/node.toml"),
        format!("{now}  WARN hyper::proto: /HOST-PATH/socket"),
        "  a continuation line with /HOST-PATH".to_string(),
    ];
    log(dir.path(), &day(molt_storage::now_secs()), &(lines.join("\n") + "\n"));

    let local = unpack(&dump(&w, 2).await.0);
    let all: String = local.values().map(|b| String::from_utf8_lossy(b).into_owned()).collect();
    for f in foreign {
        assert!(all.contains(f), "{f} is missing from the local dump");
    }

    // a second of its own: the archive is named by it
    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
    let shared = unpack(&shared_dump(&w).await.0);
    for (name, bytes) in &shared {
        let text = String::from_utf8_lossy(bytes);
        for f in foreign {
            assert!(!text.contains(f), "{f} is in the shared {name}: {text}");
        }
        assert!(!text.contains(&dir.path().display().to_string()), "a host path in {name}");
    }
    // what a diagnosis needs stays
    let session = json(&shared, "read_session.json");
    assert_eq!(session["workspaces"].as_array().map(Vec::len), Some(1), "{session}");
    assert_eq!(session["workspaces"][0]["name"], "Active Club");
    assert_eq!(session["settings"], serde_json::Value::Null);
    let status = json(&shared, "status.json");
    assert_eq!(status["member"], me.as_str());
    assert!(status["chain_sync"]["final_height"].is_u64(), "{status}");
    let log = shared.iter().find(|(n, _)| n.starts_with("log/")).map(|(_, b)| String::from_utf8_lossy(b).into_owned());
    assert_eq!(
        log.expect("a log"),
        format!(
            "{now}  WARN molt_engine::chain::sync: refused a chain block height=41 hash=0123456789ab from={me} rule=bad_sig\n\
             {now}  INFO molt_engine::net::delivery: tail resent count=3\n"
        )
    );
}
