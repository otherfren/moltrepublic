// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! `moltd` — the MoltRepublic node binary.
//!
//! The node **requires a `config.toml`** to start. It is found like this:
//!
//! * `--config <PATH>` — use exactly this file (abort if it does not exist).
//! * otherwise auto-discover, first match wins:
//!     1. `./config.toml`
//!     2. `~/config.toml`
//!     3. `~/.moltrepublic/config.toml`
//! * if none is found — abort with a hint to `--generate-config`.
//!
//! Config maintenance (each writes and exits):
//! * `--generate-config [PATH]` — write a fresh default config. Without a path
//!   it targets `~/.moltrepublic/config.toml`. Aborts if the file already
//!   exists or the path is not writable.
//! * `--repair-config <PATH>` — fix an existing config: salvage the valid
//!   fields, fill the rest with defaults, back the original up to `<PATH>.bak`.
//!
//! The config carries: whether to start headless (`[node].headless`), where
//! workspaces are stored (`[storage].workspace_dir`), how/whether an
//! anonymity network is used (`[transport.anonymity]`), and which renderer
//! the GUI starts with (`[ui].renderer`). It is parsed strictly:
//! `deny_unknown_fields` makes typos and unknown fields hard errors. The schema,
//! rendering and lenient salvage all live in the `molt-config` crate, shared
//! with the GUI so a runtime settings change round-trips through the same
//! renderer used here.
//!
//! Once started there are two modes, both driving the *same* `WalletHandle`. A
//! co-equal MCP server is **always** available over TCP on `[mcp].port`. UI mode
//! (the default) additionally runs the GUI; headless mode (`[node].headless`,
//! or automatic when the GUI cannot start) additionally serves MCP over stdio
//! (or `--mcp-tcp`).

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::Parser;
use molt_config::{
    backup_path, is_well_formed, parse, render, salvage, Config, Renderer, Settings,
};
use molt_engine::WalletHandle;
use tokio::runtime::Runtime;
use tracing_appender::non_blocking::{NonBlocking, WorkerGuard};
use tracing_subscriber::EnvFilter;

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

#[derive(Parser)]
#[command(
    name = "moltd",
    version,
    about = "MoltRepublic node - one command set, two co-equal operators (GUI + MCP)."
)]
struct Cli {
    /// Use exactly this config.toml (skips auto-discovery; aborts if missing).
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Write a default config.toml and exit. Without a path: ~/.moltrepublic/config.toml.
    #[arg(long, value_name = "PATH", num_args = 0..=1)]
    generate_config: Option<Option<PathBuf>>,

    /// Repair an existing config.toml (salvage valid fields, back up the original) and exit.
    #[arg(long, value_name = "PATH")]
    repair_config: Option<PathBuf>,

    /// Headless: expose MCP over this TCP address instead of stdio.
    #[arg(long, value_name = "ADDR")]
    mcp_tcp: Option<String>,
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // Maintenance subcommands short-circuit everything else.
    if let Some(maybe_path) = cli.generate_config {
        let path = match maybe_path {
            Some(p) => p,
            None => default_generate_path()?,
        };
        let _ = init_tracing(None);
        return generate_config(&path);
    }
    if let Some(path) = cli.repair_config {
        let _ = init_tracing(None);
        return repair_config(&path);
    }

    let config_path = resolve_config_path(cli.config.as_deref())?;
    let config = load_config(&config_path)?;
    let log_dir = config.node.log_file.then(|| {
        molt_config::log_dir(&std::path::absolute(&config_path).unwrap_or_else(|_| config_path.clone()))
    });
    // held to the end of main: dropping it flushes the file
    let log_guard = init_tracing(log_dir.as_deref());
    if log_guard.is_some() {
        let stderr_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            tracing::error!(panic = %info, "panic");
            // the release build aborts next: give the file writer its turn
            std::thread::sleep(std::time::Duration::from_millis(250));
            stderr_hook(info);
        }));
    }
    tracing::info!(path = %config_path.display(), "loaded config");
    if cfg!(debug_assertions) {
        tracing::warn!(build = "debug", release = "scripts/build-release.sh", "slow debug build");
    }

    let workspace_dir = provision_workspace_dir(&config.storage.workspace_dir)?;
    // recoverable deletes expire after 30 days
    molt_storage::purge_trash(&workspace_dir, molt_storage::TRASH_MAX_AGE_SECS);
    // the Open screen's list: every manifest under the root, plus what the
    // device-sealed key opens for the details panel of an at-rest-unencrypted
    // dir — the stored recovery phrase and the genesis' roster/charter
    let workspaces: Vec<molt_core::WorkspaceInfo> = molt_storage::scan_workspaces(&workspace_dir)
        .iter()
        .map(|e| {
            let mut w = e.info();
            // the manifest has no network label; every entry runs over the
            // one global anonymity setting, so stamp its effective label
            w.net =
                molt_core::effective_net_label(config.transport.anonymity.network.as_str())
                    .to_string();
            // the at-rest-sealed marker ("phrase") means "no device-sealed
            // key material on disk". ONLY an unsealed entry may surface those
            // details (the recovery phrase, the genesis roster/charter) — a
            // sealed marker must never hand them to the panel. A sealed
            // marker found next to still-present key material is a
            // half-unsealed dir: an inconsistency to flag and repair
            // (decrypt), not a clean encrypted=true that quietly leaks.
            if w.encrypted {
                if e.dir.join(&e.manifest.crypto.key_file).exists() {
                    tracing::warn!(
                        id = %w.id,
                        dir = %e.dir.display(),
                        "workspace marked sealed-at-rest but its device-sealed key is still present - decrypt to repair"
                    );
                }
            } else {
                w.has_seed =
                    molt_storage::read_sealed_seed(&workspace_dir, &e.dir, &w.id).is_some();
                if let Some(genesis) = molt_storage::peek_genesis(&workspace_dir, &e.dir, &w.id) {
                    if let molt_core::WorkspaceEvent::Founded { roster, agenda, .. } = genesis.body {
                        // a closed workspace has no presence knowledge —
                        // every member is honestly never-seen until traffic
                        // stamps it
                        w.members = molt_core::roster_members(&roster, 0, |_| {
                            molt_core::MemberInfo::NEVER
                        });
                        w.agenda = agenda;
                    }
                }
            }
            w
        })
        .collect();
    tracing::info!(
        dir = %workspace_dir.display(),
        found = workspaces.len(),
        "workspace directory ready"
    );
    let anonymity = &config.transport.anonymity;
    tracing::info!(
        network = ?anonymity.network,
        tor_mode = ?anonymity.tor.mode,
        tor_port = anonymity.tor.port,
        "transport anonymity configured"
    );

    // a hand-written pool may contain entries ingest would refuse; they are
    // dropped rather than shown as relays, but never silently — the operator
    // must be able to find out why their line vanished
    let relay_pool = {
        let raw: Vec<molt_core::relay::RelayEntry> = config
            .transport
            .nostr
            .relay
            .iter()
            .map(|r| molt_core::relay::RelayEntry {
                url: r.url.clone(),
                confirmed: r.confirmed,
            })
            .collect();
        let kept = molt_core::relay::sanitize_pool(&raw);
        for r in &raw {
            if !kept.iter().any(|k| k.url == r.url) {
                match molt_core::relay::normalize_relay_url(&r.url) {
                    Err(e) => tracing::warn!(url = %r.url, reason = %e, "relay dropped from config"),
                    Ok(_) => tracing::warn!(url = %r.url, "duplicate relay dropped from config"),
                }
            }
        }
        // The state an operator cannot read off their own file: entries that
        // say `confirmed = true` while the node-level switch is off are never
        // dialed. Say it at LOAD time, not only when a founding or join later
        // fails on it (2026-08-01 report).
        if molt_core::relay::pool_gap(&kept, config.transport.nostr.clearnet_enabled)
            == Some(molt_core::relay::PoolGap::NonOnionOff)
        {
            tracing::warn!(
                key = "[transport.nostr] clearnet_enabled",
                "every confirmed relay is clearnet or local and the switch is off - founding and joining will be refused"
            );
        }
        // The transport POSTURE, once, at startup: the route this config
        // actually resolves to, and one line per relay saying whether it will
        // be dialed. The relay runtime reports the same `via=` — but only
        // once something constructs it, which is after a workspace or a
        // ritual opens. "My config.toml says X and nothing connects" is
        // unanswerable at the moment the operator asks it without this.
        let nostr = &config.transport.nostr;
        molt_net::timeouts::set_relay_timeouts(nostr.connect_timeout_secs, nostr.publish_timeout_secs);
        let timeouts = molt_net::timeouts::RelayTimeouts::configured();
        if timeouts.connect.as_secs() != nostr.connect_timeout_secs
            || timeouts.publish.as_secs() != nostr.publish_timeout_secs
        {
            tracing::warn!(
                key = "[transport.nostr] connect_timeout_secs/publish_timeout_secs",
                "out of range 5..=600 - default used"
            );
        }
        tracing::info!(
            connect_s = timeouts.connect.as_secs(),
            publish_s = timeouts.publish.as_secs(),
            "relay timeouts"
        );
        let anonymity = &config.transport.anonymity;
        let mode = anonymity.tor.mode.as_str();
        match molt_net::dial::Dialer::resolve(anonymity.network.as_str(), mode, anonymity.tor.port)
        {
            Ok(d) => tracing::info!(
                network = anonymity.network.as_str(),
                via = %d.route(),
                clearnet_enabled = config.transport.nostr.clearnet_enabled,
                configured = kept.len(),
                dialable =
                    molt_core::relay::dialable(&kept, config.transport.nostr.clearnet_enabled).len(),
                "transport posture"
            ),
            // fail-closed: nothing will connect until the settings are fixed,
            // and the operator should not have to infer that from silence
            Err(e) => tracing::error!(
                network = anonymity.network.as_str(),
                tor_mode = mode,
                error = %e,
                "the anonymity settings do not resolve to a usable dialer - NOTHING will connect"
            ),
        }
        for e in &kept {
            let kind = molt_core::relay::relay_kind(&e.url);
            match molt_core::relay::relay_block(e, config.transport.nostr.clearnet_enabled) {
                None => tracing::info!(relay = %e.url, ?kind, "relay: will dial"),
                Some(b) => {
                    tracing::warn!(relay = %e.url, ?kind, blocked = ?b, "relay: will NOT dial")
                }
            }
        }
        tracing::info!(
            "for the full transport trace: RUST_LOG=molt_net=debug (dial, TLS, websocket, \
             subscription and NIP-42 stages)"
        );
        kept
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    // The initial shared session mirrors config.toml. It lives in the engine, so
    // the GUI and an MCP agent see and change the same screen / language / settings.
    let flat = molt_config::Settings::from(&config);
    let session = molt_core::SessionView {
        language: config.ui.lang.clone(),
        theme: config.ui.theme.clone(),
        settings: molt_core::SessionSettings {
            headless: config.node.headless,
            workspace_dir: config.storage.workspace_dir.clone(),
            s3_backup: config.storage.s3_backup,
            s3_endpoint: config.storage.s3_endpoint.clone(),
            s3_access_key: config.storage.s3_access_key.clone(),
            s3_secret_key: config.storage.s3_secret_key.clone(),
            s3_bucket: config.storage.s3_bucket.clone(),
            s3_interval_min: config.storage.s3_interval_min,
            s3_keep_copies: config.storage.s3_keep_copies,
            s3_max_bytes: config.storage.s3_max_bytes,
            s3_plaintext_confirmed: flat.s3_plaintext_confirmed.clone(),
            sound_message: config.storage.sound_message.clone(),
            sound_vote: config.storage.sound_vote.clone(),
            sound_poke: config.storage.sound_poke.clone(),
            poke_enabled: config.node.poke_enabled,
            poke_wake_command: config.node.poke_wake_command.clone(),
            // range-checked and filtered by the flat view
            wake_min_interval_secs: flat.wake_min_interval_secs,
            wake_on: flat.wake_on.clone(),
            wake_external_min_interval_secs: flat.wake_external_min_interval_secs,
            wake_external_daily_max: flat.wake_external_daily_max,
            wake_timeout_secs: flat.wake_timeout_secs,
            wake_chat_lines: flat.wake_chat_lines,
            log_file: flat.log_file,
            read_receipts: config.storage.read_receipts,
            font_app: config.ui.font_app,
            font_nav: config.ui.font_nav,
            font_editor: config.ui.font_editor,
            // the UI-state file; a legacy config.toml key until the first write
            discussion_groups_open: std::fs::read_to_string(molt_config::ui_state_path(&config_path))
                .ok()
                .and_then(|t| molt_config::parse_ui_state(&t))
                .map_or_else(|| flat.discussion_groups_open.clone(), |u| u.discussion_groups_open),
            mcp_port: config.mcp.port,
            mcp_allow: config.mcp.allow.clone(),
            mcp_token: config.mcp.token.clone(),
            mcp_read_token: config.mcp.read_token.clone(),
            mcp_check_token: config.mcp.check_token.clone(),
            anonymity: config.transport.anonymity.network.as_str().to_string(),
            tor_mode: config.transport.anonymity.tor.mode.as_str().to_string(),
            tor_port: config.transport.anonymity.tor.port,
            download_dir: config.storage.download_dir.clone(),
            // 0 became "sharing off" on 2026-08-16 (FP4) — say so once at
            // boot, since an old hand-written 0 used to mean "default"
            file_cap_bytes: {
                if config.storage.file_cap_bytes == Some(0) {
                    tracing::warn!(file_cap_bytes = 0, "file sharing off");
                }
                config.storage.file_cap_bytes
            },
            mirror_publish_interval_secs: config.files.mirror_publish_interval_secs,
            mirror_daily_bytes: config.files.mirror_daily_bytes,
            external_files_bytes: config.files.external_files_bytes,
            // the operator's PERSISTED clearnet decision (ADR-0004
            // amendment): a node that was told "yes, use non-onion relays"
            // starts that way instead of asking again after every restart.
            // Onion relays never depended on it.
            clearnet_relays_enabled: config.transport.nostr.clearnet_enabled,
            // the pool as configured; nothing is dialed until an entry is
            // confirmed, and a non-onion entry additionally needs the
            // decision above.
            // hand-written entries never ran ingest validation: normalize,
            // drop the unusable, collapse duplicates (relay_pool.md)
            relays: relay_pool,
            // the flat view drops a daemon URL the host rule refuses
            wallet_daemon_url: {
                if flat.wallet_daemon_url.is_empty() && !config.wallet.daemon_url.trim().is_empty() {
                    tracing::warn!(key = "[wallet].daemon_url", "daemon URL refused - not used");
                }
                flat.wallet_daemon_url.clone()
            },
            wallet_daemon_confirmed: flat.wallet_daemon_confirmed,
            wallet_daemon_login: {
                if flat.wallet_daemon_login.is_empty() && !config.wallet.daemon_login.is_empty() {
                    tracing::warn!(key = "[wallet].daemon_login", "daemon login refused - not used");
                }
                flat.wallet_daemon_login.clone()
            },
            wallet_network: flat.wallet_network.clone(),
            wiki_agent_search: flat.wiki_agent_search,
            wiki_semantic: flat.wiki_semantic,
            wiki_model_dir: flat.wiki_model_dir.clone(),
            consulate_rest: flat.consulate_rest,
            consulate_mcp: flat.consulate_mcp,
            consulate_bind: flat.consulate_bind.clone(),
            consulate_port: flat.consulate_port,
            consulate_check: flat.consulate_check,
            consulate_check_command: flat.consulate_check_command.clone(),
        },
        log_dir: match (&log_guard, &log_dir) {
            (Some(_), Some(dir)) => dir.display().to_string(),
            _ => String::new(),
        },
        // the scanned on-disk workspaces replace the demo list
        workspaces,
        // active workspace, restore lifecycle; backup orphans start EMPTY
        // and fill only from a real bucket listing (NetListBackups)
        ..molt_core::SessionView::default()
    };
    // Group is workspace-specific: outside an open workspace the node runs
    // the honest solo boot group (just this operator — no simulated peers;
    // opening a workspace swaps in its real genesis roster). The engine is
    // bound to the config file: settings changes persist to it
    // (format-preserving, atomic) and external edits of it are watched,
    // validated and mirrored into the shared session.
    let (wallet, config_store) = {
        let path = config_path.clone();
        rt.block_on(async move {
            molt_engine::spawn_with_config(molt_core::GroupConfig::solo(), session, path)
        })
        .with_context(|| format!("binding the engine to {}", config_path.display()))?
    };

    // MCP over TCP, UI + headless. The bind address and peer-IP allowlist
    // come from [mcp]; the port is open exactly while the running session
    // holds a seat key (no token, no port - set or cleared live).
    let (bind_ip, allow_all, allowlist) = parse_mcp_allow(&config.mcp.allow);
    let mcp_addr = format!("{bind_ip}:{}", config.mcp.port);
    {
        let mcp_wallet = wallet.clone();
        let listen_addr = mcp_addr.clone();
        let allowlist = allowlist.clone();
        rt.spawn(async move {
            if let Err(e) = molt_mcp::serve_tcp_live(mcp_wallet, listen_addr, allow_all, allowlist).await {
                tracing::warn!(error = %e, "MCP TCP server stopped");
            }
        });
        if molt_mcp::tcp_refusal(&config.mcp.token).is_none() {
            tracing::info!(mcp = %mcp_addr, allow = %config.mcp.allow, "MCP server listening (co-equal operator, token-gated)");
        }
    }

    if molt_core::chain::CONSULATE_READY {
        rt.spawn(molt_mcp::serve_external(wallet.clone()));
    }

    if !config.node.open_on_start.is_empty() {
        open_on_start(&rt, &wallet, config.node.open_on_start.clone());
    }

    let shutdown_wallet = wallet.clone();
    let result = if config.node.headless {
        tracing::info!("mode: headless (config: node.headless = true)");
        run_headless(
            &rt,
            wallet,
            cli.mcp_tcp.as_deref(),
            allow_all,
            allowlist,
        )
    } else {
        // UI mode (default): GUI on main thread; fall back to headless stdio
        // MCP if it can't start.
        let testing_backend = cfg!(feature = "ui-testing")
            && std::env::var_os("MOLT_UI_TESTING").is_some_and(|v| v == "1");
        #[cfg(feature = "ui-testing")]
        if testing_backend {
            // docs_archive/ui/gui_over_mcp.md step 2: the real window on the Slint
            // testing backend — no display, but the full event loop, so the
            // live mirror publishes and `ui_action` drives it over MCP.
            // Must run on this (main) thread, before the window is created.
            i_slint_backend_testing::init_integration_test_with_system_time();
            tracing::info!("mode: UI (testing backend, no display)");
        }
        // Before the first Slint object exists, and never on top of the
        // testing backend, which owns the platform already.
        if !testing_backend {
            select_renderer(config.ui.renderer);
        }
        tracing::info!("mode: UI (GUI on main thread)");
        rt.spawn(async {
            shutdown_signal().await;
            let _ = slint::invoke_from_event_loop(|| {
                let _ = slint::quit_event_loop();
            });
        });
        // The GUI greys the embedded tor-mode row unless this binary was built
        // with the in-process arti dialer (the `embedded-tor` feature, P3).
        let embedded_tor_available = cfg!(feature = "embedded-tor");
        match molt_ui::run_app(
            wallet.clone(),
            rt.handle().clone(),
            config_path.clone(),
            embedded_tor_available,
        ) {
            Ok(()) => Ok(()),
            Err(e) => {
                tracing::warn!(error = %e, "GUI unavailable; falling back to headless MCP");
                run_headless(
                    &rt,
                    wallet,
                    cli.mcp_tcp.as_deref(),
                    allow_all,
                    allowlist,
                )
            }
        }
    };

    // the close drains the outbox through relays that may not answer: after
    // a stop by signal, a second one ends it (SIGKILL always does)
    if STOP_SIGNALLED.load(std::sync::atomic::Ordering::SeqCst) {
        rt.spawn(async {
            shutdown_signal().await;
            tracing::warn!(stop = "forced", "second stop signal - exiting without the durable close");
            std::process::exit(1);
        });
    }
    // A founding or join in flight dies with the process: tell the other
    // side instead of leaving it waiting.
    rt.block_on(async {
        let _ = shutdown_wallet.execute(molt_core::Command::CreateCancel).await;
        let _ = shutdown_wallet.execute(molt_core::Command::JoinCancel).await;
        shutdown_wallet.drain_farewells(std::time::Duration::from_secs(15)).await;
    });
    // Close any open workspace durably (flush, closing snapshot, LOCK
    // release) — quitting must be as safe as the in-app close button.
    match rt.block_on(shutdown_wallet.execute(molt_core::Command::CloseWorkspace)) {
        Ok(_) => tracing::info!("workspace closed"),
        Err(error) => tracing::warn!(%error, "workspace close failed"),
    }
    // Flush any pending (debounced) config write and release the config lock.
    rt.block_on(config_store.shutdown());
    // a plain drop waits for the read on stdin, which may never end
    rt.shutdown_timeout(std::time::Duration::from_secs(5));
    result
}

// ---------------------------------------------------------------------------
// Config discovery, loading, validation
// ---------------------------------------------------------------------------

/// Resolve which config file to load. An explicit `--config` that points at a
/// missing file is a hard error; otherwise auto-discover in three locations.
fn resolve_config_path(explicit: Option<&Path>) -> anyhow::Result<PathBuf> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        anyhow::bail!(
            "--config points to a file that does not exist:\n  {}\n\n\
             Generate one with:  moltd --generate-config {}",
            p.display(),
            p.display(),
        );
    }

    let candidates = discovery_candidates();
    for c in &candidates {
        if c.is_file() {
            return Ok(c.clone());
        }
    }

    let looked = candidates
        .iter()
        .map(|c| format!("  - {}", c.display()))
        .collect::<Vec<_>>()
        .join("\n");
    anyhow::bail!(
        "no config.toml found. Looked in:\n{looked}\n\n\
         Generate one with:  moltd --generate-config [PATH]\n\
         \x20 (PATH is optional; without it, ~/.moltrepublic/config.toml is used)\n\
         Then start with:    moltd --config <path-to-config.toml>"
    );
}

/// The auto-discovery search path, in priority order.
fn discovery_candidates() -> Vec<PathBuf> {
    let mut v = vec![PathBuf::from("config.toml")];
    if let Some(home) = home_dir() {
        v.push(home.join("config.toml"));
        v.push(home.join(".moltrepublic").join("config.toml"));
    }
    v
}

/// Read and strictly parse a config file, wrapping errors with its path.
///
/// One legacy exception rides in front of the strict failure: files managed
/// before the SMP transport was removed all carry a `[transport.smp]` section
/// the strict parse now rejects — `heal_legacy` drops exactly that section
/// (and nothing else) so existing installations keep booting. The heal is
/// written back best-effort; a read-only file still boots from the healed
/// in-memory text.
fn load_config(path: &Path) -> anyhow::Result<Config> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading config {}", path.display()))?;
    // The retired mixnet, refused BY NAME rather than healed: normalizing it
    // to "none" would turn the operator's "anonymize me" into clearnet
    // behind their back, and leaving it would start a node whose every dial
    // fails with "nym not implemented" — silently, at the first connection.
    if molt_config::selects_retired_nym(&text) {
        anyhow::bail!(
            "config {}: transport.anonymity.network = \"nym\" was removed \
             (the mixnet was never implemented and every dial refuses). Set \
             it to \"tor\" or \"none\" - not changed for you, because the \
             two mean opposite things for your privacy.",
            path.display()
        );
    }
    // a file an older build wrote heals BEFORE the parse: the one class
    // that fails the strict parse (the old cap value parses and reads as
    // no cap - no rewrite for it)
    if let Some((healed, notes)) = molt_config::heal_legacy_notes(&text) {
        for note in &notes {
            eprintln!("config {}: {note}", path.display());
        }
        if let Err(write_err) = std::fs::write(path, &healed) {
            eprintln!(
                "config {}: could not persist the heal ({write_err}); \
                 booting from the healed copy in memory",
                path.display()
            );
        }
        return parse(&healed)
            .with_context(|| format!("parsing healed config {}", path.display()));
    }
    parse(&text).with_context(|| {
        format!(
            "parsing config {} (try: moltd --repair-config {})",
            path.display(),
            path.display()
        )
    })
}

// ---------------------------------------------------------------------------
// Config generation / repair
// ---------------------------------------------------------------------------

/// Default target for `--generate-config` with no path: `~/.moltrepublic/config.toml`.
fn default_generate_path() -> anyhow::Result<PathBuf> {
    let home = home_dir().context(
        "cannot determine the home directory ($HOME); \
         pass an explicit path: moltd --generate-config <path>",
    )?;
    Ok(home.join(".moltrepublic").join("config.toml"))
}

/// Write a fresh default config. Fails if the file exists or the path is not
/// writable (e.g. an unreachable directory). Creates parent directories.
/// Write the config owner-only: it carries the MCP token (and, once set,
/// the S3 secret). The runtime writer keeps whatever mode it finds, so the
/// FIRST write decides — the umask default would leave it world-readable.
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(text.as_bytes())?;
    f.sync_all()
}

fn generate_config(path: &Path) -> anyhow::Result<()> {
    if path.exists() {
        anyhow::bail!(
            "refusing to overwrite an existing file: {}\n\
             To fix a broken config instead, use:  moltd --repair-config {}",
            path.display(),
            path.display()
        );
    }
    ensure_parent_dir(path)?;
    // Mint a fresh MCP API token and write it into the config. A failing
    // CSPRNG ABORTS: an empty token starts no MCP port, and a config
    // written with one would report success for a node nobody can drive.
    let settings = Settings {
        mcp_token: molt_config::random_token()
            .with_context(|| "cannot mint an MCP token, so no config is written")?,
        ..Settings::default()
    };
    write_private(path, &render(&settings))
        .with_context(|| format!("writing {} (path not reachable?)", path.display()))?;
    let shown = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    println!("Wrote default config to {}", shown.display());
    println!();
    println!("MCP API token (shown once - HTTP clients send it as `Authorization: Bearer`, line clients as `initialize` params.token):");
    println!("    {}", settings.mcp_token);
    println!("It is stored in the config; rotate it anytime from the GUI settings (MCP tab).");
    println!();
    println!("Start with:  moltd --config {}", shown.display());
    Ok(())
}

/// Repair an existing config: salvage valid fields, default the rest, and back
/// up the original to `<path>.bak`. Requires the file to exist.
fn repair_config(path: &Path) -> anyhow::Result<()> {
    if !path.is_file() {
        anyhow::bail!(
            "nothing to repair - no file at {}\n\
             Create one with:  moltd --generate-config {}",
            path.display(),
            path.display()
        );
    }
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let parseable = is_well_formed(&text);
    let was_valid = parse(&text).is_ok();
    let mut settings = salvage(&text);
    // a broken config refuses to start; its repair must not start it open
    let minted = !was_valid && settings.mcp_token.is_empty();
    if minted {
        settings.mcp_token = molt_config::random_token()
            .with_context(|| "cannot mint an MCP token, so nothing is repaired")?;
    }

    let backup = backup_path(path);
    // through write_private, not fs::copy: a copy keeps the source's mode,
    // and the old world-readable file would live on as the backup
    write_private(&backup, &text)
        .with_context(|| format!("writing backup {} (path not reachable?)", backup.display()))?;
    // `render` alone leaves out the further keys
    let repaired = molt_config::update(&render(&settings), &settings).with_context(|| "cannot write the repaired config")?;
    write_private(path, &repaired).with_context(|| format!("writing {}", path.display()))?;

    if was_valid {
        println!(
            "Config at {} was already valid; rewrote it in normalized form.",
            path.display()
        );
    } else if parseable {
        println!(
            "Repaired {} - salvaged the valid fields, filled the rest with defaults.",
            path.display()
        );
    } else {
        println!(
            "Could not parse {} as TOML; wrote a fresh default config. \
             Copy any values you need back from the backup.",
            path.display()
        );
    }
    println!("Backup of the original: {}", backup.display());
    if minted {
        println!();
        println!("New MCP API token (shown once):");
        println!("    {}", settings.mcp_token);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Paths, workspace, runtime
// ---------------------------------------------------------------------------

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Parse the `[mcp].allow` string into `(bind_ip, allow_all, allowlist)`.
///
/// `"0.0.0.0"` anywhere means "any client" (`allow_all`). Otherwise every valid
/// IP is an allowlist entry. We bind loopback only when loopback is the sole
/// entry; any other case binds all interfaces and filters connections per peer
/// IP inside the MCP server.
fn parse_mcp_allow(allow: &str) -> (String, bool, Vec<IpAddr>) {
    let entries: Vec<&str> = allow
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let allow_all = entries.contains(&"0.0.0.0");
    let ips: Vec<IpAddr> = entries
        .iter()
        .filter_map(|e| e.parse::<IpAddr>().ok())
        .collect();
    // A LIST WE COULD NOT READ binds loopback, never the world. `allow`
    // used to reach the wide bind by falling through: an entry like
    // "localhost" parses as no IP at all, so `only_loopback` was false and
    // the socket opened on every interface. Connections were still refused
    // (the allowlist was empty), but the port was there to find — a typo is
    // not consent to expose the node.
    let understood = allow_all || !ips.is_empty();
    if !understood && !entries.is_empty() {
        eprintln!(
            "config: [mcp].allow = {allow:?} names no usable address \
             (an entry must be an IP literal, or 0.0.0.0 for any) - \
             binding loopback only"
        );
    }
    let wide = allow_all || (understood && !(ips.len() == 1 && ips[0].is_loopback()));
    let bind_ip = if wide {
        "0.0.0.0".to_string()
    } else {
        "127.0.0.1".to_string()
    };
    (bind_ip, allow_all, ips)
}

/// Expand and create the workspace directory, returning its resolved path.
/// Tilde expansion is `molt_storage::expand_tilde` — the same resolution the
/// engine uses at open time, so the scanned root and the opened root can
/// never diverge.
fn provision_workspace_dir(configured: &str) -> anyhow::Result<PathBuf> {
    let dir = molt_storage::expand_tilde(configured);
    std::fs::create_dir_all(&dir).with_context(|| {
        format!(
            "creating workspace dir {} (path not reachable?)",
            dir.display()
        )
    })?;
    Ok(dir)
}

fn ensure_parent_dir(path: &Path) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {} (path not reachable?)", parent.display()))?;
        }
    }
    Ok(())
}

/// Run the MCP server in the foreground (headless / fallback path). A `--mcp-tcp`
/// override reuses the same peer-IP allowlist and token as the always-on endpoint.
fn run_headless(
    rt: &Runtime,
    wallet: WalletHandle,
    mcp_tcp: Option<&str>,
    allow_all: bool,
    allowlist: Vec<IpAddr>,
) -> anyhow::Result<()> {
    rt.block_on(async {
        tokio::select! {
            r = async {
                match mcp_tcp {
                    // without a seat key the node stays up, port closed
                    Some(addr) => {
                        tracing::info!(%addr, "MCP transport: tcp");
                        molt_mcp::serve_tcp_live(wallet, addr.to_string(), allow_all, allowlist).await
                    }
                    None => {
                        tracing::info!("MCP transport: stdio");
                        molt_mcp::serve_stdio(wallet).await
                    }
                }
            } => r.map_err(anyhow::Error::from),
            () = shutdown_signal() => Ok(()),
        }
    })
}

/// Resolves on SIGTERM or SIGINT - a service stop or a Ctrl-C. Never
/// resolves if a handler cannot be installed (logged; the stop is then
/// the default, a hard kill).
async fn shutdown_signal() {
    shutdown_signal_inner().await;
    STOP_SIGNALLED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// The run phase ended on a stop signal.
static STOP_SIGNALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

async fn shutdown_signal_inner() {
    use tokio::signal::unix::{signal, SignalKind};
    let (mut term, mut int) = match (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) {
        (Ok(t), Ok(i)) => (t, i),
        (t, i) => {
            let error = t.err().or(i.err()).map(|e| e.to_string()).unwrap_or_default();
            tracing::warn!(%error, "signal handler unavailable - a stop is a hard kill");
            std::future::pending().await
        }
    };
    tokio::select! {
        _ = term.recv() => tracing::info!(signal = "SIGTERM", "stopping"),
        _ = int.recv() => tracing::info!(signal = "SIGINT", "stopping"),
    }
}

/// `[node] open_on_start`: open `id` without a client. A refusal (unknown
/// id, phrase-sealed, busy) is a warning and the node stays up - whoever
/// operates it decides.
fn open_on_start(rt: &Runtime, wallet: &WalletHandle, id: String) {
    match rt.block_on(wallet.execute(molt_core::Command::OpenWorkspace { id: id.clone() })) {
        Ok(_) => tracing::info!(key = "[node].open_on_start", workspace = %id, "opened"),
        Err(error) => {
            tracing::warn!(key = "[node].open_on_start", workspace = %id, %error, "not opened");
        }
    }
}

/// `openmls=off`: the whole crate, deliberately - its per-frame ERROR
/// lines duplicate the failure the group runtime reports (not its
/// diagnostics; `RUST_LOG` brings those back).
/// `rmcp=error`: the SDK logs INFO per HTTP request, and a WARN for the
/// version fallback every current Claude Code client goes through.
const DEFAULT_LOG_FILTER: &str = "info,zbus=error,openmls=off,rmcp=error";

/// Install the renderer `[ui] renderer` asks for. Must run before any Slint
/// object exists (the platform is set once per process) and never when
/// another backend already owns it. A refused selection is a warning, not a
/// stop: Slint then picks for itself, exactly as `auto` does.
fn select_renderer(renderer: Renderer) {
    let env = std::env::var("SLINT_BACKEND").ok();
    let Some((backend, name)) = renderer_selection(renderer, env.as_deref()) else {
        return;
    };
    match slint::BackendSelector::new()
        .backend_name(backend.to_string())
        .renderer_name(name.to_string())
        .select()
    {
        Ok(()) => tracing::info!(backend, renderer = name, "renderer selected (ui.renderer)"),
        Err(e) => {
            tracing::warn!(backend, renderer = name, error = %e, "renderer unavailable")
        }
    }
}

/// The `(backend, renderer)` pair to select, or `None` to let Slint decide.
///
/// `SLINT_BACKEND` wins over the config key, and that needs this early exit:
/// an explicit `BackendSelector` choice would OVERRIDE the variable, because
/// `select_internal` only fills the selector's *empty* slots from it
/// (`get_or_insert_with`, i-slint-backend-selector 1.17 `api.rs`). Skipping
/// the selection hands the choice back to Slint's own `create_backend`, which
/// reads the variable - so a one-off trial stays a one-off trial.
fn renderer_selection(
    renderer: Renderer,
    slint_backend: Option<&str>,
) -> Option<(&'static str, &'static str)> {
    if slint_backend.is_some_and(|v| !v.is_empty()) {
        return None;
    }
    match renderer {
        Renderer::Auto => None,
        Renderer::Software => Some(("winit", "software")),
        Renderer::Gl => Some(("winit", "femtovg")),
    }
}

/// Logs go to stderr — in headless/stdio mode, stdout is the MCP channel —
/// and, with `log_dir`, to a daily file there under the same filter. The
/// returned guard flushes the file when dropped: keep it until exit. `None`
/// = no file (not asked for, or refused - said once on stderr).
///
/// zbus is capped at ERROR by default: the XDG-portal request pattern
/// (client creates the Request proxy before the portal creates the object)
/// makes zbus emit a scary-but-harmless "Failed to populate properties
/// cache via GetAll" WARN on every portal interaction — Slint's
/// color-scheme query at startup, the file picker. A user cannot act on
/// it and nothing is broken, so it does not belong in their terminal.
/// `RUST_LOG` overrides the filter for debugging - except that a value
/// which does not mention openmls (or rmcp) keeps it quiet (round 3: `RUST_LOG=info`
/// on a headless node printed 182 openmls ERROR lines for the resends a
/// restart provokes, which the engine already classifies as stale).
fn init_tracing(log_dir: Option<&Path>) -> Option<WorkerGuard> {
    use tracing_subscriber::util::SubscriberInitExt;
    let filter = EnvFilter::new(effective_log_filter(std::env::var("RUST_LOG").ok().as_deref()));
    let (writer, guard) = log_dir
        .and_then(|dir| match file_sink(dir) {
            Ok(sink) => Some(sink),
            Err(error) => {
                eprintln!("log file off: {}: {error}", dir.display());
                None
            }
        })
        .unzip();
    subscriber(filter, writer).init();
    guard
}

/// The daily log file under `dir` (created owner-only: a log names members
/// and relays), pruned to [`molt_config::LOG_KEEP_FILES`].
fn file_sink(dir: &Path) -> anyhow::Result<(NonBlocking, WorkerGuard)> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    let appender = tracing_appender::rolling::RollingFileAppender::builder()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix(molt_config::LOG_FILE_PREFIX)
        .filename_suffix(molt_config::LOG_FILE_SUFFIX)
        .max_log_files(molt_config::LOG_KEEP_FILES)
        .build(dir)?;
    Ok(tracing_appender::non_blocking(appender))
}

/// stderr as ever, plus `file` in the format `molt_core::log_tail` reads.
fn subscriber(
    filter: EnvFilter,
    file: Option<NonBlocking>,
) -> impl tracing::Subscriber + Send + Sync + 'static {
    use tracing_subscriber::layer::SubscriberExt;
    let file = file.map(|writer| {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .fmt_fields(OneLine::<1>::default())
            .with_writer(writer)
    });
    tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .fmt_fields(OneLine::<0>::default())
                .with_writer(std::io::stderr),
        )
        .with(file)
}

/// The default field format, one line per event whatever a value holds:
/// values carry other members' text. `SINK` keeps the layers' types apart -
/// fmt layers that share a field formatter TYPE share each span's fields.
#[derive(Default)]
struct OneLine<const SINK: u8>(tracing_subscriber::fmt::format::DefaultFields);

impl<'writer, const SINK: u8> tracing_subscriber::fmt::FormatFields<'writer> for OneLine<SINK> {
    fn format_fields<R: tracing_subscriber::field::RecordFields>(
        &self,
        mut writer: tracing_subscriber::fmt::format::Writer<'writer>,
        fields: R,
    ) -> std::fmt::Result {
        let mut text = String::new();
        self.0.format_fields(tracing_subscriber::fmt::format::Writer::new(&mut text), fields)?;
        for c in text.chars() {
            if breaks_a_line(c) {
                write!(writer, "{}", c.escape_default())?;
            } else {
                writer.write_char(c)?;
            }
        }
        Ok(())
    }
}

/// Control characters, line separators and the marks that reorder text.
fn breaks_a_line(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// The filter to install: the default, or `RUST_LOG` with `openmls=off`
/// and `rmcp=error` appended unless it names that crate itself.
fn effective_log_filter(env: Option<&str>) -> String {
    let Some(v) = env.map(str::trim).filter(|v| !v.is_empty()) else {
        return DEFAULT_LOG_FILTER.to_string();
    };
    let mut out = v.to_string();
    for (krate, quiet) in [("openmls", "openmls=off"), ("rmcp", "rmcp=error")] {
        if !v.contains(krate) {
            out.push(',');
            out.push_str(quiet);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().expect("valid ip literal")
    }

    /// `EnvFilter::new` drops only a bad directive (with an eprintln);
    /// `try_new` refuses it, so a typo in the default is a red test here,
    /// not a quieter terminal.
    #[test]
    fn the_default_log_filter_parses_and_silences_openmls() {
        let filter = EnvFilter::try_new(DEFAULT_LOG_FILTER).expect("a valid filter");
        assert!(filter.to_string().contains("openmls=off"));
    }

    #[test]
    fn a_rust_log_that_forgets_openmls_gets_it_appended() {
        assert_eq!(effective_log_filter(None), DEFAULT_LOG_FILTER);
        assert_eq!(effective_log_filter(Some("")), DEFAULT_LOG_FILTER);
        assert_eq!(effective_log_filter(Some("molt_net=debug,rmcp=warn")), "molt_net=debug,rmcp=warn,openmls=off");
        assert_eq!(effective_log_filter(Some("debug,openmls=info,rmcp=info")), "debug,openmls=info,rmcp=info");
        assert!(EnvFilter::try_new(effective_log_filter(Some("info"))).is_ok());
    }

    /// Field 2026-11: a `RUST_LOG=info` node logged rmcp's three INFO lines
    /// per MCP call (388k a day); naming rmcp still raises it.
    #[test]
    fn a_rust_log_that_forgets_rmcp_keeps_it_quiet() {
        assert_eq!(effective_log_filter(Some("info")), "info,openmls=off,rmcp=error");
        assert_eq!(effective_log_filter(Some("info,openmls=info")), "info,openmls=info,rmcp=error");
        assert_eq!(effective_log_filter(Some("info,rmcp=info")), "info,rmcp=info,openmls=off");
        assert_eq!(effective_log_filter(Some("openmls=info,rmcp=debug")), "openmls=info,rmcp=debug");
        assert!(EnvFilter::try_new(effective_log_filter(Some("info"))).is_ok());
    }

    fn daily_files(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .expect("the log dir exists")
            .map(|e| e.expect("entry").path())
            .filter(|p| {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                molt_core::log_tail::is_daily_file(
                    name,
                    molt_config::LOG_FILE_PREFIX,
                    molt_config::LOG_FILE_SUFFIX,
                )
            })
            .collect()
    }

    /// The sink creates its directory and writes what the reader parses:
    /// a level per line, the filter applied, no colour codes - not even in
    /// the span fields the stderr layer formatted first.
    #[test]
    fn the_file_sink_writes_lines_the_log_reader_parses() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("logs").join("config");
        let (writer, guard) = file_sink(&dir).expect("a sink");
        let filter = EnvFilter::try_new("info").expect("a filter");
        tracing::subscriber::with_default(subscriber(filter, Some(writer)), || {
            let span = tracing::info_span!("dial", relay = "ws://relay");
            let _in = span.enter();
            tracing::warn!(error = "refused", "dial failed");
            tracing::debug!("not at this level");
        });
        drop(guard);
        let files = daily_files(&dir);
        assert_eq!(files.len(), 1, "{files:?}");
        let text = std::fs::read_to_string(&files[0]).expect("readable");
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert_eq!(text.lines().count(), 1, "{text:?}");
        assert_eq!(molt_core::log_tail::level_of(&text), Some("WARN"), "{text:?}");
        assert!(text.contains("dial failed") && text.contains("relay=\"ws://relay\""), "{text:?}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).expect("dir").permissions().mode();
            assert_eq!(mode & 0o077, 0, "{mode:o}");
        }
    }

    /// One event is one line, whatever text its values and spans carry.
    #[test]
    fn a_logged_value_cannot_start_a_line() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (writer, guard) = file_sink(tmp.path()).expect("a sink");
        let filter = EnvFilter::try_new("info").expect("a filter");
        let text = "a\n2026-01-01T00:00:00.000000Z ERROR molt_engine: b\r\u{1b}[2K\u{2028}\u{202e}c";
        tracing::subscriber::with_default(subscriber(filter, Some(writer)), || {
            let span = tracing::info_span!("from", peer = %text);
            let _in = span.enter();
            tracing::warn!(name = %text, quoted = text, debug = ?text, "{text}");
            tracing::info!("next");
        });
        drop(guard);
        let log = std::fs::read_to_string(&daily_files(tmp.path())[0]).expect("readable");
        assert_eq!(log.lines().count(), 2, "{log:?}");
        assert!(!log.contains(['\r', '\u{1b}', '\u{2028}', '\u{202e}']), "{log:?}");
        assert!(log.contains(r"name=a\n2026-01-01"), "the text stays readable: {log}");
    }

    #[test]
    fn a_log_dir_that_cannot_be_made_is_an_error_not_a_panic() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let file = tmp.path().join("occupied");
        std::fs::write(&file, "").expect("write");
        assert!(file_sink(&file.join("logs")).is_err());
    }

    #[test]
    fn allow_default_binds_loopback_only() {
        let (bind, all, list) = parse_mcp_allow("127.0.0.1");
        assert_eq!(bind, "127.0.0.1");
        assert!(!all);
        assert_eq!(list, vec![ip("127.0.0.1")]);
    }

    #[test]
    fn allow_zero_means_any() {
        let (bind, all, list) = parse_mcp_allow("0.0.0.0");
        assert_eq!(bind, "0.0.0.0");
        assert!(all);
        // 0.0.0.0 is a valid IP, so it lands in the list too — harmless when allow_all.
        assert_eq!(list, vec![ip("0.0.0.0")]);
    }

    #[test]
    fn allow_comma_list_binds_all_and_collects_ips() {
        let (bind, all, list) = parse_mcp_allow("127.0.0.1, 192.168.1.10 , 10.0.0.5");
        assert_eq!(bind, "0.0.0.0"); // more than loopback -> bind all, filter per peer
        assert!(!all);
        assert_eq!(
            list,
            vec![ip("127.0.0.1"), ip("192.168.1.10"), ip("10.0.0.5")]
        );
    }

    #[test]
    fn allow_ignores_blank_and_garbage_entries() {
        let (_, all, list) = parse_mcp_allow(" , not-an-ip, 192.168.0.2 ,");
        assert!(!all);
        assert_eq!(list, vec![ip("192.168.0.2")]);
    }

    /// `auto` installs nothing: Slint keeps its own choice.
    #[test]
    fn auto_leaves_the_backend_to_slint() {
        assert_eq!(renderer_selection(Renderer::Auto, None), None);
    }

    #[test]
    fn software_and_gl_name_a_winit_renderer() {
        assert_eq!(
            renderer_selection(Renderer::Software, None),
            Some(("winit", "software"))
        );
        assert_eq!(
            renderer_selection(Renderer::Gl, None),
            Some(("winit", "femtovg"))
        );
    }

    /// A set `SLINT_BACKEND` must stay a one-off trial. Selecting explicitly
    /// would beat it (the selector only fills its empty slots from the
    /// variable), so a set variable skips the selection entirely.
    #[test]
    fn the_env_var_wins_over_the_config_key() {
        assert_eq!(
            renderer_selection(Renderer::Software, Some("winit-femtovg")),
            None
        );
        assert_eq!(renderer_selection(Renderer::Gl, Some("winit-software")), None);
        assert_eq!(renderer_selection(Renderer::Auto, Some("winit-software")), None);
        // an empty variable is not a choice
        assert_eq!(
            renderer_selection(Renderer::Software, Some("")),
            Some(("winit", "software"))
        );
    }

    /// **L5: a list we cannot read binds loopback, not the world.**
    ///
    /// `allow = "localhost"` is the obvious way to write the intended
    /// setting and parses as no IP at all. That fell through to the wide
    /// bind: connections were refused (the allowlist was empty) but the
    /// port stood open on every interface. A typo is not consent to expose
    /// the node.
    #[test]
    fn an_unreadable_allowlist_binds_loopback() {
        for typo in ["localhost", "loopback", "any", "::1 or so", "0.0.0.0.0"] {
            let (bind, all, list) = parse_mcp_allow(typo);
            assert_eq!(bind, "127.0.0.1", "{typo:?} must not open every interface");
            assert!(!all, "{typo:?} is not an explicit any");
            assert!(list.is_empty(), "{typo:?} names no peer");
        }
        // an empty setting is the shipped default's shape, and stays loopback
        assert_eq!(parse_mcp_allow("").0, "127.0.0.1");
        // …while the deliberate wide binds are untouched
        assert_eq!(parse_mcp_allow("0.0.0.0").0, "0.0.0.0");
        assert_eq!(parse_mcp_allow("192.168.1.10").0, "0.0.0.0");
    }

    fn repaired_token(original: &str) -> String {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, original).expect("write");
        repair_config(&path).expect("repair");
        let text = std::fs::read_to_string(&path).expect("read back");
        parse(&text).expect("a valid config").mcp.token
    }

    /// Every key a client runs with is still there after a repair, and none
    /// is made up.
    #[test]
    fn a_repair_keeps_the_further_keys() {
        let keys = |original: &str| {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("config.toml");
            std::fs::write(&path, original).expect("write");
            repair_config(&path).expect("repair");
            let mcp = parse(&std::fs::read_to_string(&path).expect("read back")).expect("a valid config").mcp;
            (mcp.token, mcp.read_token, mcp.check_token)
        };
        let all = "[mcp]\ntoken = \"a\"\nread_token = \"b\"\ncheck_token = \"c\"\n";
        let want = ("a".to_string(), "b".to_string(), "c".to_string());
        assert_eq!(keys(all), want);
        assert_eq!(keys(&format!("{all}port = \"x\"\n")), want, "a broken one too");
        assert_eq!(keys("[mcp]\ntoken = \"a\"\n"), ("a".to_string(), String::new(), String::new()));
    }

    /// A broken config refuses to start; its repair must not start it with
    /// authentication off.
    #[test]
    fn repairing_a_broken_config_mints_a_token() {
        assert!(!repaired_token("[mcp\ntoken = \"x\"").is_empty(), "unparseable");
        assert!(!repaired_token("[mcp]\nport = \"x\"\n").is_empty(), "token key lost");
        assert_eq!(repaired_token("[mcp]\ntoken = \"kept\"\nport = \"x\"\n"), "kept");
    }

    /// A valid config keeps what it already runs with, an empty token included.
    #[test]
    fn repairing_a_valid_config_keeps_its_token() {
        assert_eq!(repaired_token("[mcp]\ntoken = \"\"\n"), "");
    }
}
