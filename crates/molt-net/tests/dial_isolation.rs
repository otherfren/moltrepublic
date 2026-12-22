// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! Which circuit identity each dialing call site presents, and that no
//! source file outside a short list opens a socket or picks the direct route.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use molt_net::dial::{Dialer, RelayGateKeeper};
use molt_net::dip_lane::{DipLane, Partner};
use molt_net::invite::RitualMsg;
use molt_net::monero_rpc::{daemon_height, DaemonTransport};
use molt_net::ritual_net::{GroupChannel, RitualNet};
use molt_net::s3::{S3Client, S3Config};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const RELAYS: [&str; 2] = ["ws://a.example.test", "ws://b.example.test"];

/// The `(username, host)` pairs a SOCKS proxy was handed.
type Identities = BTreeSet<(String, String)>;
type Seen = Arc<Mutex<Identities>>;

async fn read_field(s: &mut TcpStream) -> std::io::Result<String> {
    let mut len = [0u8; 1];
    s.read_exact(&mut len).await?;
    let mut field = vec![0u8; usize::from(len[0])];
    s.read_exact(&mut field).await?;
    Ok(String::from_utf8_lossy(&field).into_owned())
}

/// Negotiate, record, grant the CONNECT and hang up.
async fn record(mut s: TcpStream, seen: Seen) -> std::io::Result<()> {
    let mut ver = [0u8; 1];
    s.read_exact(&mut ver).await?;
    read_field(&mut s).await?; // the offered methods
    s.write_all(&[0x05, 0x02]).await?;
    s.read_exact(&mut ver).await?;
    let user = read_field(&mut s).await?;
    read_field(&mut s).await?; // the password
    s.write_all(&[0x01, 0x00]).await?;
    let mut head = [0u8; 4];
    s.read_exact(&mut head).await?;
    let host = if head[3] == 0x03 { read_field(&mut s).await? } else { "not a name".to_string() };
    seen.lock().expect("seen").insert((user, host));
    let mut port = [0u8; 2];
    s.read_exact(&mut port).await?;
    s.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0]).await
}

async fn recording_proxy() -> (u16, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let seen = Seen::default();
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((s, _)) = listener.accept().await {
            tokio::spawn(record(s, log.clone()));
        }
    });
    (port, seen)
}

/// Run `dial` until the proxy saw `new` identities it had not seen before
/// (`0`: for two seconds), and return the new ones.
async fn step<F: std::future::Future>(seen: &Seen, new: usize, dial: F) -> Identities {
    let before = seen.lock().expect("seen").clone();
    let fresh = || seen.lock().expect("seen").difference(&before).cloned().collect::<BTreeSet<_>>();
    let watch = async {
        let limit = Duration::from_secs(if new == 0 { 2 } else { 20 });
        let _ = tokio::time::timeout(limit, async {
            while new == 0 || fresh().len() < new {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        // one identity too many would follow at once
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let dial = async {
        dial.await;
        std::future::pending::<()>().await;
    };
    tokio::select! {
        () = watch => {}
        () = dial => {}
    }
    fresh()
}

/// On one resolved route every purpose has its own circuit identity per
/// host; the same purpose dialed again reuses it.
#[tokio::test]
async fn every_purpose_and_host_has_its_own_circuit_identity() {
    let (port, seen) = recording_proxy().await;
    let base = Dialer::resolve("tor", "local", port).expect("dialer");
    let relays: Vec<String> = RELAYS.iter().map(ToString::to_string).collect();
    let mut got: Vec<(&str, usize, Identities)> = Vec::new();

    for (inbox, wraps, sk) in [("inbox 1", "wraps 1", [1u8; 32]), ("inbox 2", "wraps 2", [2u8; 32])] {
        let net = RitualNet::new(base.clone(), relays.clone(), &sk).expect("ritual net");
        got.push((inbox, 2, step(&seen, 2, net.inbox()).await));
        let msg = RitualMsg::RecoverRefused { member: "m".into(), reason: "r".into(), attempt: "a".into() };
        let to = net.pk_hex();
        got.push((wraps, 0, step(&seen, 0, net.send_ritual(&to, &msg)).await));
    }
    for (sub, publish, again, seed) in [
        ("group 1", "publish 1", "group 1 again", [3u8; 32]),
        ("group 2", "publish 2", "group 2 again", [4u8; 32]),
    ] {
        let chan = GroupChannel::new(base.clone(), relays.clone(), seed);
        got.push((sub, 2, step(&seen, 2, chan.subscribe()).await));
        got.push((publish, 2, step(&seen, 2, chan.publish_frame(&[5u8; 32], b"frame")).await));
        let chan = GroupChannel::new(base.clone(), relays.clone(), seed);
        got.push((again, 0, step(&seen, 0, chan.subscribe()).await));
    }
    let keeper = RelayGateKeeper::default();
    // the gate knows no plaintext clearnet relay; the hosts are the same
    let secure: Vec<String> = relays.iter().map(|r| r.replace("ws://", "wss://")).collect();
    keeper.set(&secure);
    let lane = DipLane::new(base.clone(), keeper.gate());
    for (hears, writes, id) in [("hears a", "writes a", "a"), ("hears b", "writes b", "b")] {
        let partner = Partner { id: id.into(), relays: secure.clone() };
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let listener = async {
            let _on = lane.listen(partner.clone(), Arc::new(|_, _| vec![[1; 32]]), Arc::new(|_, _, _, _| true), 0, tx).expect("listener");
            std::future::pending::<()>().await;
        };
        got.push((hears, 2, step(&seen, 2, listener).await));
        let event = vec![vec![0; molt_net::dip_lane::EVENT_LEN[0]]];
        got.push((writes, 2, step(&seen, 2, lane.send(&partner, &[1; 32], 0, &event, &|_, _, _| Some([0; 32]))).await));
    }
    // the same host as relay a, so only the purpose can tell them apart
    let config = S3Config::from_settings("https://a.example.test", "AK", "SK", "bucket", "").expect("config");
    let s3 = S3Client::new(config, base.clone());
    got.push(("s3", 1, step(&seen, 1, s3.probe_bucket()).await));
    let daemon = DaemonTransport::new("https://a.example.test", "", true, true, &base).expect("daemon");
    got.push(("wallet daemon", 1, step(&seen, 1, daemon_height(daemon, "mainnet")).await));
    let probe = molt_net::tor_probe::probe(&base, Some(RELAYS[0]), None);
    got.push(("tor test", 1, step(&seen, 1, probe).await));

    for (purpose, want, fresh) in &got {
        assert_eq!(fresh.len(), *want, "{purpose}: {fresh:?}");
        for (user, host) in fresh {
            assert!(user.ends_with(&format!("-{host}")), "{purpose}: {user} for {host}");
        }
        let hosts: BTreeSet<_> = fresh.iter().map(|(_, h)| h).collect();
        assert_eq!(hosts.len(), *want, "{purpose}: one identity per host");
    }
    let all = seen.lock().expect("seen");
    let users: BTreeSet<_> = all.iter().map(|(u, _)| u).collect();
    assert_eq!(users.len(), all.len(), "no identity spans two hosts");
}

/// The storage client has no direct exception, a loopback endpoint included.
#[tokio::test]
async fn the_storage_client_dials_only_the_proxy_under_tor() {
    let (port, seen) = recording_proxy().await;
    let server = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let endpoint = format!("http://127.0.0.1:{}", server.local_addr().expect("addr").port());
    let config = S3Config::from_settings(&endpoint, "AK", "SK", "bucket", &endpoint).expect("config");
    let s3 = S3Client::new(config, Dialer::resolve("tor", "local", port).expect("dialer"));
    assert!(s3.probe_bucket().await.is_err(), "the proxy hangs up");
    assert_eq!(seen.lock().expect("seen").len(), 1, "through the proxy");
    let direct = tokio::time::timeout(Duration::from_millis(300), server.accept()).await;
    assert!(direct.is_err(), "nothing dialed the server");
}

fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        if path.is_dir() {
            if name != "tests" {
                rust_files(&path, out);
            }
        } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
            out.push(path);
        }
    }
}

/// Sockets are opened, and the direct route is chosen, only here. A new
/// entry needs the reason why it may bypass the configured route.
const ALLOWED: &[(&str, &str, usize)] = &[
    // the one opener, `network = none`, and the matches on the route
    ("molt-net/src/dial.rs", "TcpStream::connect", 1),
    ("molt-net/src/dial.rs", "Dialer::direct()", 1),
    ("molt-net/src/dial.rs", "Route::Direct", 5),
    // a local daemon or relay: a proxy refuses private addresses
    ("molt-net/src/monero_rpc.rs", "Dialer::direct()", 1),
    ("molt-net/src/relay_ws.rs", "Route::Direct", 1),
    // the SOCKS proxy itself
    ("molt-net/src/tor_probe.rs", "TcpStream::connect", 1),
];

#[test]
fn sockets_are_opened_only_at_the_listed_places() {
    const NEEDLES: [&str; 9] = [
        "TcpStream::connect",
        "TcpSocket",
        "UdpSocket",
        "UnixStream::connect",
        "lookup_host",
        "to_socket_addrs",
        "connect_async",
        "Dialer::direct()",
        "Route::Direct",
    ];
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("crates/");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates).expect("crates") {
        let src = entry.expect("entry").path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files);
        }
    }
    assert!(files.len() > 100, "the walk found the sources: {}", files.len());
    let mut found: BTreeMap<(String, &str), usize> = BTreeMap::new();
    for file in files {
        let text = std::fs::read_to_string(&file).expect("source");
        let rel = file.strip_prefix(crates).expect("below crates/").to_string_lossy().into_owned();
        // an inline test module runs to its closing brace in column 0
        let mut in_tests = false;
        for line in text.lines() {
            let module = line.trim_start_matches("pub(crate) ").strip_prefix("mod ");
            if module.is_some_and(|m| m.ends_with("tests {")) {
                in_tests = true;
            } else if in_tests && line == "}" {
                in_tests = false;
            }
            if in_tests || line.trim_start().starts_with("//") {
                continue;
            }
            for needle in NEEDLES {
                *found.entry((rel.clone(), needle)).or_default() += line.matches(needle).count();
            }
        }
    }
    found.retain(|_, n| *n > 0);
    let allowed: BTreeMap<(String, &str), usize> =
        ALLOWED.iter().map(|(f, n, c)| (((*f).to_string(), *n), *c)).collect();
    assert_eq!(found, allowed, "found (left) against ALLOWED (right)");
}
