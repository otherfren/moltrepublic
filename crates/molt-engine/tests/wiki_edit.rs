// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **What an agent can WRITE to the wiki**, over a real engine
//! (`docs_archive/memory/wiki_semantic_gaps.md` §7 step 5): structured edits
//! against the current base instead of a hand-written positional diff,
//! and a refusal AT THE CALL when one of them cannot land.

mod common;

use common::{spawn_solo, still_building};
use std::time::Duration;

use molt_core::{AllowWarnings, Command, MoltError, Reply, Surface, WikiEdit};
use molt_engine::WalletHandle;

/// The graph is built OFF the actor, so a read (and an `add_relation`,
/// which resolves against it) may refuse until it is there.
async fn settle(w: &WalletHandle, cmd: Command) -> Result<Reply, MoltError> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        match w.execute(cmd.clone()).await {
            Err(MoltError::IndexBuilding { .. }) => {}
            Ok(reply) if still_building(&reply) => {}
            other => return other,
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the wiki index never finished"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Propose an edit set, nothing more.
async fn propose(
    w: &WalletHandle,
    edits: Vec<WikiEdit>,
    allow_warnings: AllowWarnings,
) -> Result<Reply, MoltError> {
    settle(
        w,
        Command::WikiEdit {
            edits,
            dry_run: false,
            allow_warnings,
            supersedes: None,
            repair_links: true,
        },
    )
    .await
}

/// Edit and approve: the proposal is a real threshold vote, m = 1 here.
async fn edit(w: &WalletHandle, edits: Vec<WikiEdit>) -> Result<(), MoltError> {
    let reply = propose(w, edits, AllowWarnings::NONE).await?;
    let Reply::Proposed { id, .. } = reply else {
        panic!("unexpected: {reply:?}");
    };
    w.execute(Command::Approve { proposal: id, note: None }).await?;
    Ok(())
}

/// The refusal text of a rejected edit set.
async fn refusal(w: &WalletHandle, edits: Vec<WikiEdit>) -> String {
    match propose(w, edits, AllowWarnings::NONE).await {
        Err(e) => e.to_string(),
        Ok(other) => panic!("expected a refusal, got {other:?}"),
    }
}

async fn doc(w: &WalletHandle, path: &str) -> String {
    match settle(w, Command::WikiGet { path: path.to_string() })
        .await
        .expect("the document is there")
    {
        Reply::WikiDocument { content, .. } => content,
        other => panic!("unexpected: {other:?}"),
    }
}

async fn open_proposals(w: &WalletHandle) -> usize {
    match w.execute(Command::LIST_ALL_PROPOSALS).await.expect("list") {
        Reply::Proposals { proposals, .. } => proposals.len(),
        other => panic!("unexpected: {other:?}"),
    }
}

fn content(path: &str, body: &str) -> WikiEdit {
    WikiEdit::Content {
        path: path.to_string(),
        content: body.to_string(),
    }
}

/// One call, every op: the engine folds them onto a working copy in
/// order, diffs it against the base and proposes THAT patch - so an
/// agent contributes without ever writing a hunk header.
#[tokio::test]
async fn every_edit_kind_lands_in_the_base() {
    let w = spawn_solo();
    edit(
        &w,
        vec![
            content("acme.md", "# Acme\n"),
            content("people/anna.md", "# Anna\n\nWorks somewhere.\n"),
            content("old.md", "# Old\n"),
            content("gone.md", "# Gone\n"),
        ],
    )
    .await
    .expect("the first documents");

    edit(
        &w,
        vec![
            WikiEdit::Replace {
                path: "people/anna.md".to_string(),
                old: "Works somewhere.".to_string(),
                new: "Works at the office.".to_string(),
            },
            WikiEdit::SetProps {
                path: "people/anna.md".to_string(),
                props: serde_json::json!({ "type": "person", "tags": ["berlin"] })
                    .as_object()
                    .expect("an object")
                    .clone(),
            },
            WikiEdit::AddRelation {
                path: "people/anna.md".to_string(),
                predicate: "works_at".to_string(),
                target: "acme.md".to_string(),
                display: Some("Acme".to_string()),
            },
            WikiEdit::Rename {
                from: "old.md".to_string(),
                to: "notes/new.md".to_string(),
            },
            WikiEdit::Delete {
                path: "gone.md".to_string(),
            },
        ],
    )
    .await
    .expect("the second changeset");

    assert_eq!(
        doc(&w, "people/anna.md").await,
        "---\ntags:\n  - \"berlin\"\ntype: \"person\"\n---\n# Anna\n\nWorks at the office.\n\n[[works_at::acme.md|Acme]]\n"
    );
    assert_eq!(doc(&w, "notes/new.md").await, "# Old\n");
    let missing = settle(&w, Command::WikiGet { path: "gone.md".to_string() }).await;
    assert!(missing.is_err(), "the deletion landed: {missing:?}");

    // …and the relation is a REAL edge, the same one a header key writes
    let Reply::WikiLinks { edges, .. } = settle(
        &w,
        Command::WikiLinks {
            path: "people/anna.md".to_string(),
            direction: Some("out".to_string()),
            predicate: Some("works_at".to_string()),
            limit: 0,
            cursor: 0,
        },
    )
    .await
    .expect("links")
    else {
        panic!("wrong reply")
    };
    assert_eq!(edges.len(), 1, "{edges:?}");
    assert_eq!(edges[0].path, "acme.md");
}

/// The feedback loop the positional diff lacked: an edit that cannot land
/// is refused AT THE CALL, with the reason - and nothing at all is
/// proposed, not even the edits that would have worked.
#[tokio::test]
async fn an_edit_that_cannot_land_is_refused_and_proposes_nothing() {
    let w = spawn_solo();
    edit(&w, vec![content("a.md", "one\ntwo\none\n")])
        .await
        .expect("a document");
    let before = open_proposals(&w).await;

    let ambiguous = refusal(
        &w,
        vec![
            content("fresh.md", "# Fresh\n"),
            WikiEdit::Replace {
                path: "a.md".to_string(),
                old: "one".to_string(),
                new: "eins".to_string(),
            },
        ],
    )
    .await;
    assert!(
        ambiguous.contains("occurs 2 times in a.md"),
        "say how often: {ambiguous}"
    );
    assert_eq!(open_proposals(&w).await, before, "nothing was proposed");
    assert_eq!(doc(&w, "a.md").await, "one\ntwo\none\n", "and nothing wrote");

    for (edits, want) in [
        (
            vec![WikiEdit::Replace {
                path: "a.md".to_string(),
                old: "drei".to_string(),
                new: "x".to_string(),
            }],
            "old not found in a.md",
        ),
        (
            vec![WikiEdit::Delete {
                path: "nope.md".to_string(),
            }],
            "no such document: nope.md",
        ),
        (
            vec![WikiEdit::Rename {
                from: "a.md".to_string(),
                to: "a.md".to_string(),
            }],
            "already exists: a.md",
        ),
        (
            vec![WikiEdit::Rename {
                from: "a.md".to_string(),
                to: "/x.md".to_string(),
            }],
            "invalid path: /x.md",
        ),
        (
            vec![WikiEdit::Rename {
                from: "a.md".to_string(),
                to: ".hidden/a.md".to_string(),
            }],
            "invalid path: .hidden/a.md",
        ),
        (
            vec![WikiEdit::Create {
                path: "x\ny.md".to_string(),
                content: "a\n".to_string(),
            }],
            "invalid path: x\\ny.md",
        ),
        (
            vec![WikiEdit::Content {
                path: "d/.x.md".to_string(),
                content: "a\n".to_string(),
            }],
            "invalid path: d/.x.md",
        ),
        (
            vec![WikiEdit::SetProps {
                path: "a.md".to_string(),
                props: serde_json::json!({ "ok": true })
                    .as_object()
                    .expect("an object")
                    .clone(),
            }],
            "ok: value outside the header subset",
        ),
        (
            vec![WikiEdit::AddRelation {
                path: "a.md".to_string(),
                predicate: "works at".to_string(),
                target: "a.md".to_string(),
                display: None,
            }],
            "not a relation key: works at",
        ),
        (
            vec![WikiEdit::AddRelation {
                path: "a.md".to_string(),
                predicate: "knows".to_string(),
                target: "Nobody".to_string(),
                display: None,
            }],
            "no document named Nobody",
        ),
        (
            vec![content("a.md", "one\ntwo\none\n")],
            "nothing to change",
        ),
        (Vec::new(), "no edits"),
    ] {
        let got = refusal(&w, edits).await;
        assert!(got.contains(want), "wanted `{want}`, got `{got}`");
    }
    assert_eq!(open_proposals(&w).await, before, "no edit ever proposed");
}

/// G11: `replace` matches a substring, so the `## Quellen` anchor sits
/// inside every `### Quellen (Sitz B)` block too. A repeated one-line
/// `old` names the lines it hit - without them the caller cannot see
/// which occurrence is the surprise.
#[tokio::test]
async fn a_repeated_one_line_old_names_the_lines_it_hit() {
    let w = spawn_solo();
    edit(
        &w,
        vec![content(
            "q.md",
            "# Q\n\n## Quellen\n\n- a\n\n### Quellen (Sitz B)\n\n- b\n",
        )],
    )
    .await
    .expect("a document");

    let got = refusal(
        &w,
        vec![WikiEdit::Replace {
            path: "q.md".to_string(),
            old: "## Quellen".to_string(),
            new: "## Q2".to_string(),
        }],
    )
    .await;
    assert!(
        got.contains("occurs 2 times in q.md (lines 3, 7)"),
        "name where it hit: {got}"
    );

    // an `old` that already spans lines cannot be pinned to one of them
    let multi = refusal(
        &w,
        vec![WikiEdit::Replace {
            path: "q.md".to_string(),
            old: "\n\n- ".to_string(),
            new: "\nX".to_string(),
        }],
    )
    .await;
    assert!(
        multi.contains("occurs 2 times in q.md -") && !multi.contains("lines"),
        "no line list for a multi-line old: {multi}"
    );
}

/// A one-key `set_props` must touch ONE line. The header is a member's
/// text: re-emitting it whole would hand the voters a diff over the whole
/// block for a one-key change, and they would have to read all of it to
/// see that nothing else moved.
#[tokio::test]
async fn set_props_changes_one_line_of_a_written_header() {
    let w = spawn_solo();
    let before = "---\ntype: person\n# who they are\naliases: [P. Mueller, Mueller]\ntags:\n  - berlin\n  - gruender\nborn: 1975\n---\n# P.\n\nSchreibt.\n";
    edit(&w, vec![content("p.md", before)])
        .await
        .expect("a document with a written header");
    edit(
        &w,
        vec![WikiEdit::SetProps {
            path: "p.md".to_string(),
            props: serde_json::json!({ "born": 1976 })
                .as_object()
                .expect("an object")
                .clone(),
        }],
    )
    .await
    .expect("one scalar");

    let after = doc(&w, "p.md").await;
    let changed: Vec<(&str, &str)> = before
        .lines()
        .zip(after.lines())
        .filter(|(a, b)| a != b)
        .collect();
    assert_eq!(
        changed,
        [("born: 1975", "born: 1976")],
        "one line, and it is the key's:\n{after}"
    );
    assert_eq!(
        before.lines().count(),
        after.lines().count(),
        "no line added or dropped:\n{after}"
    );

    // …and a NEW key is appended, still leaving the rest byte-identical
    edit(
        &w,
        vec![WikiEdit::SetProps {
            path: "p.md".to_string(),
            props: serde_json::json!({ "status": "draft", "type": null })
                .as_object()
                .expect("an object")
                .clone(),
        }],
    )
    .await
    .expect("one added, one removed");
    let last = doc(&w, "p.md").await;
    assert!(last.contains("# who they are"), "the comment survives: {last}");
    assert!(!last.contains("type: person"), "the removal landed: {last}");
    assert!(
        last.contains("born: 1976\nstatus: \"draft\"\n"),
        "a new key is appended after the existing ones: {last}"
    );
}

/// A header the parser would not read back is refused rather than
/// written: the fold does not read headers, so a broken one would only
/// surface as a document that lost its properties.
#[tokio::test]
async fn a_header_the_parser_cannot_read_refuses_the_edit() {
    let w = spawn_solo();
    // B5 refuses such a header by default; the fixture asks for it
    let reply = settle(
        &w,
        Command::WikiEdit {
            edits: vec![content("a.md", "---\n- not a mapping\n---\n# A\n")],
            dry_run: false,
            allow_warnings: AllowWarnings::All(true),
            repair_links: true,
            supersedes: None,
        },
    )
    .await
    .expect("a document with a broken header");
    let Reply::Proposed { id, .. } = reply else {
        panic!("unexpected: {reply:?}");
    };
    w.execute(Command::Approve { proposal: id, note: None }).await.expect("applies");
    let got = refusal(
        &w,
        vec![WikiEdit::SetProps {
            path: "a.md".to_string(),
            props: serde_json::json!({ "type": "note" })
                .as_object()
                .expect("an object")
                .clone(),
        }],
    )
    .await;
    assert!(got.contains("header unreadable"), "{got}");
}

/// `wiki_resolve` says the ambiguity out loud - the check an agent needs
/// before it writes a link, since resolution is case-exact and silent.
#[tokio::test]
async fn wiki_resolve_names_both_candidates_for_an_ambiguous_basename() {
    let w = spawn_solo();
    edit(
        &w,
        vec![
            content("people/anna.md", "---\naliases: [Chefin]\n---\n# Anna\n"),
            content("orga/anna.md", "# Anna, Orga\n"),
            content("acme.md", "# Acme\n"),
        ],
    )
    .await
    .expect("three documents");

    let resolve = |name: &str| Command::WikiResolve {
        name: name.to_string(),
    };
    let Reply::WikiResolve {
        exact, candidates, ..
    } = settle(&w, resolve("anna")).await.expect("resolve")
    else {
        panic!("wrong reply")
    };
    assert_eq!(exact, None, "two documents, no binding");
    let named: Vec<(String, String)> = candidates
        .iter()
        .map(|c| (c.path.clone(), c.via.clone()))
        .collect();
    assert_eq!(
        named,
        [
            ("orga/anna.md".to_string(), "basename".to_string()),
            ("people/anna.md".to_string(), "basename".to_string()),
        ]
    );

    // the unambiguous ones: a path, an alias, and the "did you mean"
    for (name, want, via) in [
        ("acme.md", "acme.md", "path"),
        ("acme", "acme.md", "basename"),
        ("Chefin", "people/anna.md", "alias"),
    ] {
        let Reply::WikiResolve {
            exact, candidates, ..
        } = settle(&w, resolve(name)).await.expect("resolve")
        else {
            panic!("wrong reply")
        };
        assert_eq!(exact.as_deref(), Some(want), "{name}");
        assert_eq!(candidates.first().map(|c| c.via.as_str()), Some(via), "{name}");
    }
    let Reply::WikiResolve {
        exact, candidates, ..
    } = settle(&w, resolve("ACME")).await.expect("resolve")
    else {
        panic!("wrong reply")
    };
    assert_eq!(exact, None, "resolution is case-exact");
    assert_eq!(
        candidates
            .iter()
            .map(|c| (c.path.as_str(), c.via.as_str()))
            .collect::<Vec<_>>(),
        [("acme.md", "case")],
        "…but the real spelling is offered"
    );
}

/// The other half of the feedback loop (§1.1): a RAW `wiki_patch` that
/// does not apply to the current base is refused at propose instead of
/// becoming a vote that dies as VOID.
#[tokio::test]
async fn a_raw_patch_that_does_not_apply_is_refused_at_propose() {
    let w = spawn_solo();
    edit(&w, vec![content("a.md", "hello\nworld\n")])
        .await
        .expect("a document");
    let stale = "diff --git a/a.md b/a.md\n--- a/a.md\n+++ b/a.md\n@@ -1,2 +1,2 @@\n hello\n-welt\n+monde\n";
    let err = w
        .execute(Command::Propose {
            surface: Surface::Memory,
            payload: serde_json::json!({ "op": "wiki_patch", "summary": "x", "value": stale }),
        })
        .await
        .expect_err("a stale patch is refused");
    assert!(
        err.to_string().contains("patch does not apply"),
        "with the reason: {err}"
    );
    // …and a good one still proposes
    let good = "diff --git a/a.md b/a.md\n--- a/a.md\n+++ b/a.md\n@@ -1,2 +1,2 @@\n hello\n-world\n+welt\n";
    w.execute(Command::Propose {
        surface: Surface::Memory,
        payload: serde_json::json!({ "op": "wiki_patch", "summary": "x", "value": good }),
    })
    .await
    .expect("a patch that applies still proposes");
}

/// B4 (`docs_archive/reviews/mcp_agent_friction_fixes.md`): a dry run answers the
/// patch, its summary and the warnings, and proposes nothing.
#[tokio::test]
async fn a_dry_run_shows_the_patch_and_proposes_nothing() {
    let w = spawn_solo();
    let edits = vec![content("a.md", "---\ntitle: A\n---\ntext\n")];
    let reply = settle(
        &w,
        Command::WikiEdit {
            edits,
            dry_run: true,
            allow_warnings: AllowWarnings::NONE,
            supersedes: None,
            repair_links: true,
        },
    )
    .await
    .expect("a dry run is fine");
    let Reply::WikiPreview { patch, summary, warnings, .. } = reply else {
        panic!("unexpected: {reply:?}");
    };
    assert!(patch.contains("+++ b/a.md") && patch.contains("+title: A"), "the patch: {patch}");
    assert_eq!(summary, "+1");
    assert!(warnings.is_empty());
    assert_eq!(open_proposals(&w).await, 0, "nothing was proposed");
}

/// B5: a header the parser reads differently than written (an unquoted
/// `[[link]]` value is a nested list) REFUSES the call, naming the key;
/// `allow_warnings` proposes it anyway, with the warning on the reply.
#[tokio::test]
async fn a_header_warning_refuses_unless_allowed() {
    let w = spawn_solo();
    let body = "---\ntitle: A\nsuccessor_of: [[b.md]]\n---\ntext\n";
    let text = refusal(&w, vec![content("a.md", body)]).await;
    assert!(text.contains("successor_of") && text.contains("allow_warnings"), "names the key and the way out: {text}");
    assert_eq!(open_proposals(&w).await, 0);
    let reply = settle(
        &w,
        Command::WikiEdit {
            edits: vec![content("a.md", body)],
            dry_run: false,
            allow_warnings: AllowWarnings::All(true),
            repair_links: true,
            supersedes: None,
        },
    )
    .await
    .expect("allowed");
    let Reply::Proposed { warnings, channel, .. } = reply else {
        panic!("unexpected: {reply:?}");
    };
    assert!(warnings.iter().any(|w| w.contains("successor_of")), "the warning rides the reply: {warnings:?}");
    assert!(matches!(channel, molt_core::ChannelRef::Patch { .. }), "the reply names the discussion channel");
    assert_eq!(open_proposals(&w).await, 1);
}

/// B4: `supersedes` withdraws the own open proposal it corrects in the same
/// step; a foreign or decided one refuses the whole call.
#[tokio::test]
async fn a_superseding_edit_withdraws_the_old_proposal() {
    let w = spawn_solo();
    let first = settle(
        &w,
        Command::WikiEdit {
            edits: vec![content("a.md", "---\ntitle: A\nprice_eur: 1500\n---\n")],
            dry_run: false,
            allow_warnings: AllowWarnings::NONE,
            repair_links: true,
            supersedes: None,
        },
    )
    .await
    .expect("proposes");
    let Reply::Proposed { id: old, .. } = first else {
        panic!("unexpected: {first:?}");
    };
    let second = settle(
        &w,
        Command::WikiEdit {
            edits: vec![content("a.md", "---\ntitle: A\nprice_eur: 1499\n---\n")],
            dry_run: false,
            allow_warnings: AllowWarnings::NONE,
            repair_links: true,
            supersedes: Some(old),
        },
    )
    .await
    .expect("supersedes");
    let Reply::Proposed { id: new, .. } = second else {
        panic!("unexpected: {second:?}");
    };
    assert_ne!(old, new);
    let Reply::Proposals { proposals, .. } = w.execute(Command::LIST_ALL_PROPOSALS).await.expect("list") else {
        panic!("list");
    };
    let state = |id| proposals.iter().find(|p| p.id == id).map(|p| (p.state, p.withdrawn));
    assert_eq!(state(old), Some((molt_core::ProposalState::Rejected, true)), "the old one is withdrawn");
    assert_eq!(state(new), Some((molt_core::ProposalState::Proposed, false)));
    // superseding a decided proposal refuses before anything moves
    let text = match settle(
        &w,
        Command::WikiEdit {
            edits: vec![content("b.md", "text\n")],
            dry_run: false,
            allow_warnings: AllowWarnings::NONE,
            repair_links: true,
            supersedes: Some(old),
        },
    )
    .await
    {
        Err(e) => e.to_string(),
        Ok(other) => panic!("expected a refusal, got {other:?}"),
    };
    assert!(text.contains(&format!("proposal {} is already withdrawn", old.0)) || text.contains("is already rejected"), "{text}");
    assert_eq!(open_proposals(&w).await, 2, "nothing new was proposed");
}

/// B6: a vote answers with the record after it; approving an already
/// applied proposal is the same reply, not an error; an unknown id reads
/// as a number, not a Rust type.
#[tokio::test]
async fn a_vote_answers_with_the_record_and_late_approvals_are_fine() {
    let w = spawn_solo();
    let reply = settle(
        &w,
        Command::WikiEdit {
            edits: vec![content("a.md", "text\n")],
            dry_run: false,
            allow_warnings: AllowWarnings::NONE,
            repair_links: true,
            supersedes: None,
        },
    )
    .await
    .expect("proposes");
    let Reply::Proposed { id, .. } = reply else {
        panic!("unexpected: {reply:?}");
    };
    let vote = w.execute(Command::Approve { proposal: id, note: None }).await.expect("approves");
    let Reply::Vote { id: vid, state, approvals, threshold, channel, held_for_secs, head, held } = vote else {
        panic!("unexpected: {vote:?}");
    };
    assert_eq!((vid, state, approvals, threshold), (id, molt_core::ProposalState::Applied, 1, 1));
    assert_eq!(channel, molt_core::ChannelRef::Patch { id });
    // this solo group is not chain-governed: nothing paces a seal, and
    // there is no chain head to name
    assert_eq!((held_for_secs, head, held), (None, 0, None));
    let again = w.execute(Command::Approve { proposal: id, note: None }).await.expect("a late approval is not an error");
    assert!(matches!(again, Reply::Vote { state: molt_core::ProposalState::Applied, .. }));
    let err = w
        .execute(Command::Approve { proposal: molt_core::ProposalId(99_999), note: None })
        .await
        .expect_err("unknown");
    assert_eq!(err.to_string(), "unknown proposal 99999");
}

/// `ontology.yaml` is YAML, not a page: a document fence around a nested
/// mapping is no front matter and gets no `header` warning.
#[tokio::test]
async fn the_schema_file_gets_no_header_warning() {
    let w = spawn_solo();
    let reply = propose(
        &w,
        vec![content("ontology.yaml", "---\nversion: 1\ntypes:\n  person: {properties: [born]}\n...\n")],
        AllowWarnings::NONE,
    )
    .await
    .expect("proposes without a header warning");
    let Reply::Proposed { warnings, .. } = reply else {
        panic!("unexpected: {reply:?}");
    };
    assert!(warnings.iter().all(|w| !w.starts_with("header")), "{warnings:?}");
}

/// D3/D4 (`docs_archive/wiki/wiki_ontology_schema_plan.md` §5.3): `{op: schema}` derives
/// `ontology.yaml` from the wiki, readable under `dry_run`, proposed as a
/// normal vote that lands in the base; an empty wiki gets the template.
#[tokio::test]
async fn the_schema_op_derives_and_proposes_the_file() {
    let empty = spawn_solo();
    let Reply::WikiPreview { patch, .. } = settle(
        &empty,
        Command::WikiEdit {
            edits: vec![WikiEdit::Schema],
            dry_run: true,
            allow_warnings: AllowWarnings::NONE,
            supersedes: None,
            repair_links: true,
        },
    )
    .await
    .expect("a dry run")
    else {
        panic!("not a preview");
    };
    assert!(patch.contains("+++ b/ontology.yaml") && patch.contains("+properties: [title, aliases, tags]"), "{patch}");

    let w = spawn_solo();
    edit(
        &w,
        vec![
            content("people/anna.md", "---\ntype: person\nborn: 1970\n---\n# Anna\n"),
            content("people/bob.md", "---\ntype: person\n---\n# Bob\n"),
        ],
    )
        .await
        .expect("two pages");
    edit(&w, vec![WikiEdit::Schema]).await.expect("the schema op proposes and applies");
    let schema = doc(&w, "ontology.yaml").await;
    assert!(schema.contains("  person: {folder: people, properties: [born]}\n"), "{schema}");

    let text = refusal(&w, vec![WikiEdit::Schema]).await;
    assert!(text.contains("already exists: ontology.yaml"), "{text}");
    let text = refusal(&w, vec![WikiEdit::Schema, content("b.md", "# B\n")]).await;
    assert!(text.contains("schema is a vote of its own"), "{text}");
}

/// Wait until the graph is held, so the edge and whole-wiki checks run.
async fn index(w: &WalletHandle) {
    settle(w, Command::WikiHealth { limit: 0 }).await.expect("health");
}

async fn preview_warnings(w: &WalletHandle, edits: Vec<WikiEdit>) -> Vec<String> {
    match settle(
        w,
        Command::WikiEdit { edits, dry_run: true, allow_warnings: AllowWarnings::NONE, supersedes: None, repair_links: true },
    )
    .await
    .expect("a dry run")
    {
        Reply::WikiPreview { warnings, .. } => warnings,
        other => panic!("unexpected: {other:?}"),
    }
}

fn schema_lines(warnings: &[String]) -> Vec<String> {
    warnings.iter().filter(|w| w.starts_with("schema: ")).cloned().collect()
}

const SCHEMA: &str = "version: 1\nrequired: [type]\ntypes:\n  person: {}\n  work: {}\npredicates:\n  wrote: {from: [person], to: [work]}\n";

/// Issue 23: a draft with predicates names the flags it lacks, in the
/// file and as a `schema` warning; the template says nothing.
#[tokio::test]
async fn the_schema_op_warns_about_missing_flags() {
    let empty = spawn_solo();
    assert!(schema_lines(&preview_warnings(&empty, vec![WikiEdit::Schema]).await).is_empty());

    let w = spawn_solo();
    edit(&w, vec![content("a.md", "[[knows::b.md]]\n"), content("b.md", "# B\n")]).await.expect("two pages");
    index(&w).await;
    let lines = schema_lines(&preview_warnings(&w, vec![WikiEdit::Schema]).await);
    assert_eq!(lines, vec!["schema: ontology.yaml: no predicate flags".to_string()]);
    edit(&w, vec![WikiEdit::Schema]).await.expect("proposes and applies");
    let text = doc(&w, "ontology.yaml").await;
    assert!(
        text.contains("# flags to add per predicate: same_type, symmetric, transitive, navigation, locator, text\npredicates:\n"),
        "{text}"
    );
    let flagged = text.replace("knows: {}", "knows: {symmetric: true}");
    assert!(schema_lines(&preview_warnings(&w, vec![content("ontology.yaml", &flagged)]).await).is_empty());
}

/// D2: a violation warns with code `schema` and never refuses; `dry_run`
/// shows it, `allow_warnings` naming it changes nothing, and the raw
/// propose path (the GUI's) carries it too.
#[tokio::test]
async fn a_schema_violation_warns_and_never_refuses() {
    let w = spawn_solo();
    edit(&w, vec![content("ontology.yaml", SCHEMA), content("a.md", "---\ntype: person\n---\n")])
        .await
        .expect("schema and a page");
    index(&w).await;
    let robot = || vec![content("b.md", "---\ntype: robot\n---\n[[wrote::a.md]]\n")];
    let want = vec!["schema: b.md: undeclared_type type robot".to_string()];
    assert_eq!(schema_lines(&preview_warnings(&w, robot()).await), want);
    let Reply::Proposed { warnings, .. } = propose(&w, robot(), AllowWarnings::NONE).await.expect("never refused") else {
        panic!("not proposed");
    };
    assert_eq!(schema_lines(&warnings), want);
    let edge = vec![content("c.md", "---\ntype: work\n---\n[[wrote::a.md]]\n")];
    let Reply::Proposed { warnings, .. } =
        propose(&w, edge, AllowWarnings::Codes(vec!["schema".to_string()])).await.expect("acknowledged")
    else {
        panic!("not proposed");
    };
    assert_eq!(schema_lines(&warnings), vec!["schema: c.md: endpoint_type wrote -> a.md (person)".to_string()]);
    let raw = w
        .execute(Command::Propose {
            surface: Surface::Memory,
            payload: serde_json::json!({
                "op": "wiki_patch",
                "value": common::wiki_add("d.md", "# D"),
                "summary": "+1",
            }),
        })
        .await
        .expect("the raw path proposes");
    let Reply::Proposed { warnings, .. } = raw else { panic!("not proposed") };
    assert_eq!(schema_lines(&warnings), vec!["schema: d.md: missing_required key type".to_string()]);
}

/// The raw propose path codes its header warning too: a page at path
/// `schema` reads as `header: schema: …`, never as a schema warning.
#[tokio::test]
async fn the_raw_path_codes_its_header_warning() {
    let w = spawn_solo();
    let raw = w
        .execute(Command::Propose {
            surface: Surface::Memory,
            payload: serde_json::json!({ "op": "wiki_patch", "value": common::wiki_add("schema", "---\n- x\n---"), "summary": "+1" }),
        })
        .await
        .expect("the raw path proposes");
    let Reply::Proposed { warnings, .. } = raw else { panic!("not proposed") };
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].starts_with("header: schema: "), "{warnings:?}");
}

/// No schema, no `schema` warning: health says `missing`.
#[tokio::test]
async fn without_a_schema_nothing_warns() {
    let w = spawn_solo();
    let warnings = preview_warnings(&w, vec![content("b.md", "---\ntype: robot\n---\n")]).await;
    assert!(schema_lines(&warnings).is_empty(), "{warnings:?}");
}

/// An edit of the schema itself warns about the schema it leaves.
#[tokio::test]
async fn a_schema_breaking_edit_warns() {
    let w = spawn_solo();
    edit(&w, vec![content("ontology.yaml", SCHEMA), content("a.md", "---\ntype: person\n---\n")])
        .await
        .expect("schema and a page");
    edit(&w, vec![content("b.md", "---\ntype: work\n---\n")]).await.expect("a second page");
    index(&w).await;
    let lines = schema_lines(&preview_warnings(&w, vec![content("ontology.yaml", "version: 1\ntypes: [\n")]).await);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("schema: ontology.yaml: yaml: "), "{lines:?}");
    let lines = schema_lines(&preview_warnings(&w, vec![WikiEdit::Delete { path: "ontology.yaml".to_string() }]).await);
    assert_eq!(lines, vec!["schema: ontology.yaml removed".to_string()]);
    let stricter = "version: 1\nrequired: [type, status]\ntypes: {person: {}, work: {}}\n";
    let lines = schema_lines(&preview_warnings(&w, vec![content("ontology.yaml", stricter)]).await);
    assert_eq!(lines, vec!["schema: 2 violations under the new schema".to_string()]);
}

/// At most ten lines, then the count of the rest.
#[tokio::test]
async fn a_long_tail_is_capped() {
    let w = spawn_solo();
    let keys: Vec<String> = (0..12).map(|i| format!("k{i:02}")).collect();
    edit(&w, vec![content("ontology.yaml", &format!("version: 1\nrequired: [{}]\n", keys.join(", ")))])
        .await
        .expect("schema");
    let lines = schema_lines(&preview_warnings(&w, vec![content("a.md", "# A\n")]).await);
    assert_eq!(lines.len(), 11, "{lines:?}");
    assert_eq!(lines[0], "schema: a.md: missing_required key k00");
    assert_eq!(lines[10], "schema: +2 more");
}

/// B1 (`mcp_agent_friction_fixes_round_2.md`): `create` is the op that
/// cannot become a rewrite. A free path lands; an occupied one refuses,
/// in the base and in the working copy this call built.
#[tokio::test]
async fn a_create_refuses_an_occupied_path() {
    let w = spawn_solo();
    edit(
        &w,
        vec![WikiEdit::Create {
            path: "a.md".to_string(),
            content: "# A\n".to_string(),
        }],
    )
    .await
    .expect("a free path creates");
    assert_eq!(doc(&w, "a.md").await, "# A\n");

    let text = refusal(
        &w,
        vec![WikiEdit::Create {
            path: "a.md".to_string(),
            content: "# Other\n".to_string(),
        }],
    )
    .await;
    assert!(text.contains("already exists: a.md"), "with the reason: {text}");
    assert_eq!(open_proposals(&w).await, 1, "only the create landed");

    // …and the working copy counts too: a create after this call's own
    // delete of the same path is still a rewrite in disguise
    let text = refusal(
        &w,
        vec![
            WikiEdit::Delete {
                path: "a.md".to_string(),
            },
            WikiEdit::Create {
                path: "a.md".to_string(),
                content: "# Other\n".to_string(),
            },
        ],
    )
    .await;
    assert!(text.contains("already exists: a.md"), "with the reason: {text}");
    // a second create in one batch collides with the first
    let text = refusal(
        &w,
        vec![
            WikiEdit::Create {
                path: "b.md".to_string(),
                content: "# B\n".to_string(),
            },
            WikiEdit::Create {
                path: "b.md".to_string(),
                content: "# B again\n".to_string(),
            },
        ],
    )
    .await;
    assert!(text.contains("already exists: b.md"), "with the reason: {text}");
}

/// B2 (G10): the engine holds every open proposal's paths, so a second
/// writer hears about the collision at the call instead of as a phantom
/// rejection once the other card seals.
#[tokio::test]
async fn a_path_in_an_open_proposal_warns() {
    let w = spawn_solo();
    let first = settle(
        &w,
        Command::WikiEdit {
            edits: vec![content("standards/xep.md", "# XEP\n")],
            dry_run: false,
            allow_warnings: AllowWarnings::NONE,
            repair_links: true,
            supersedes: None,
        },
    )
    .await
    .expect("proposes");
    let Reply::Proposed { id: open, .. } = first else {
        panic!("unexpected: {first:?}");
    };

    let want = format!("standards/xep.md is in open proposal {} by me", open.0);
    let text = refusal(&w, vec![content("standards/xep.md", "# XEP, differently\n")]).await;
    assert!(text.contains(&want), "names the card and its proposer: {text}");

    // a dry run answers the same warning and proposes nothing
    let preview = settle(
        &w,
        Command::WikiEdit {
            edits: vec![content("standards/xep.md", "# XEP, differently\n")],
            dry_run: true,
            allow_warnings: AllowWarnings::NONE,
            repair_links: true,
            supersedes: None,
        },
    )
    .await
    .expect("a dry run is fine");
    let Reply::WikiPreview { warnings, .. } = preview else {
        panic!("unexpected: {preview:?}");
    };
    assert!(warnings.iter().any(|s| s.contains(&want)), "{warnings:?}");
    assert_eq!(open_proposals(&w).await, 1, "nothing new was proposed");

    // …and `allow_warnings` writes it anyway
    let reply = settle(
        &w,
        Command::WikiEdit {
            edits: vec![content("standards/xep.md", "# XEP, differently\n")],
            dry_run: false,
            allow_warnings: AllowWarnings::All(true),
            repair_links: true,
            supersedes: None,
        },
    )
    .await
    .expect("allowed");
    let Reply::Proposed { warnings, .. } = reply else {
        panic!("unexpected: {reply:?}");
    };
    assert!(warnings.iter().any(|s| s.contains(&want)), "the warning rides the reply: {warnings:?}");
    assert_eq!(open_proposals(&w).await, 2);
}

/// B2's rename half (G19): no-new-dangling-edge is a property of a state,
/// not of one proposal - an open card still writing the old path is what
/// the renamer cannot see.
#[tokio::test]
async fn a_rename_warns_about_a_link_an_open_proposal_still_writes() {
    let w = spawn_solo();
    edit(&w, vec![content("people/anna.md", "# Anna\n"), content("acme.md", "# Acme\n")])
        .await
        .expect("the base");
    let reply = settle(
        &w,
        Command::WikiEdit {
            edits: vec![content("acme.md", "# Acme\n\nRun by [[people/anna]].\n")],
            dry_run: false,
            allow_warnings: AllowWarnings::NONE,
            repair_links: true,
            supersedes: None,
        },
    )
    .await
    .expect("proposes");
    let Reply::Proposed { id: open, .. } = reply else {
        panic!("unexpected: {reply:?}");
    };
    let text = refusal(
        &w,
        vec![WikiEdit::Rename {
            from: "people/anna.md".to_string(),
            to: "menschen/anna.md".to_string(),
        }],
    )
    .await;
    assert!(
        text.contains(&format!("leaves a link in open proposal {}", open.0)),
        "names the card: {text}"
    );
}

/// **E1 (R19)**: the name check reads the tree the WHOLE edit list
/// leaves. Left's round-3 case: one call frees two aliases on one page
/// and claims them on a page it creates in the same call - measured
/// against the BASE that read as a collision three times over and forced
/// `allow_warnings: true`, which then hid every other warning too.
#[tokio::test]
async fn an_alias_this_call_frees_is_no_collision() {
    let w = spawn_solo();
    edit(
        &w,
        vec![content(
            "standards/atproto-repository.md",
            "---\naliases:\n  - \"Merkle Search Tree\"\n  - \"MST\"\n---\n# Repository\n",
        )],
    )
    .await
    .expect("the page that holds the names");
    // the graph is built off the actor; a read waits for it
    settle(&w, Command::WikiResolve { name: "x".to_string() })
        .await
        .expect("the graph is there");

    let reply = propose(
        &w,
        vec![
            WikiEdit::SetProps {
                path: "standards/atproto-repository.md".to_string(),
                props: match serde_json::json!({ "aliases": ["Repository"] }) {
                    serde_json::Value::Object(m) => m,
                    _ => unreachable!(),
                },
            },
            WikiEdit::Create {
                path: "primitive/merkle-search-tree.md".to_string(),
                content: "---\ntitle: Merkle Search Tree\naliases:\n  - \"MST\"\n---\n# MST\n"
                    .to_string(),
            },
        ],
        AllowWarnings::NONE,
    )
    .await
    .expect("the alias moves without an acknowledgement");
    let Reply::Proposed { warnings, .. } = reply else {
        panic!("unexpected: {reply:?}");
    };
    assert!(warnings.is_empty(), "nothing to warn about: {warnings:?}");
}

/// …and a collision the SAME call really creates still warns, with the
/// code that acknowledges it.
#[tokio::test]
async fn a_collision_inside_one_call_still_warns() {
    let w = spawn_solo();
    edit(&w, vec![content("seed.md", "# Seed\n")]).await.expect("a base");
    // the graph is built off the actor; a read waits for it
    settle(&w, Command::WikiResolve { name: "x".to_string() })
        .await
        .expect("the graph is there");

    let text = refusal(
        &w,
        vec![
            WikiEdit::Create {
                path: "a.md".to_string(),
                content: "---\naliases:\n  - \"MST\"\n---\n# A\n".to_string(),
            },
            WikiEdit::Create {
                path: "b.md".to_string(),
                content: "---\naliases:\n  - \"MST\"\n---\n# B\n".to_string(),
            },
        ],
    )
    .await;
    assert!(
        text.contains("name_collision: alias \"MST\" already names"),
        "coded and named: {text}"
    );
}

/// **E1**: `allow_warnings` takes a LIST of codes - one acknowledged
/// warning no longer waves through the rest, which is what made a stale
/// warning cost the caller every real one.
#[tokio::test]
async fn allow_warnings_takes_the_codes_it_acknowledges() {
    let w = spawn_solo();
    edit(
        &w,
        vec![content(
            "organisationen/signal-foundation.md",
            "---\naliases:\n  - \"Signal\"\n---\n# Signal Foundation\n",
        )],
    )
    .await
    .expect("the page that holds the name");
    // the graph is built off the actor; a read waits for it
    settle(&w, Command::WikiResolve { name: "x".to_string() })
        .await
        .expect("the graph is there");

    let open = propose(&w, vec![content("standards/xep.md", "# XEP\n")], AllowWarnings::NONE)
        .await
        .expect("an open card");
    let Reply::Proposed { id: open, .. } = open else {
        panic!("unexpected: {open:?}");
    };

    // one call that trips BOTH: the open path and the alias
    let edits = || {
        vec![
            content("standards/xep.md", "# XEP, differently\n"),
            WikiEdit::Create {
                path: "apps/signal.md".to_string(),
                content: "---\naliases:\n  - \"Signal\"\n---\n# Signal\n".to_string(),
            },
        ]
    };
    let text = match propose(&w, edits(), AllowWarnings::Codes(vec!["open_path".to_string()])).await
    {
        Err(e) => e.to_string(),
        Ok(other) => panic!("the second code is not acknowledged: {other:?}"),
    };
    assert!(text.contains("name_collision:"), "the unacknowledged one: {text}");
    assert!(
        !text.contains(&format!("open_path: standards/xep.md is in open proposal {}", open.0)),
        "the acknowledged one is gone: {text}"
    );

    let reply = propose(
        &w,
        edits(),
        AllowWarnings::Codes(vec!["open_path".to_string(), "name_collision".to_string()]),
    )
    .await
    .expect("both codes acknowledged proposes");
    let Reply::Proposed { warnings, .. } = reply else {
        panic!("unexpected: {reply:?}");
    };
    assert_eq!(warnings.len(), 2, "both still ride the reply: {warnings:?}");
}

/// **E2 (R15)**: a rename carries its incoming links with it. Left's
/// round-3 case: `standards/lexicon.md` moved and five pages that wrote
/// the path kept pointing at nothing - `paths` named one file, `warnings`
/// was empty, and only `wiki_links {direction: in}` could have found them.
/// The repair is no warning: the caller asked for the rename. But the
/// vote carries five pages it did not name, so the reply reports them.
#[tokio::test]
async fn a_rename_repairs_the_base_links_that_name_the_old_path() {
    let w = spawn_solo();
    let mut base = vec![content("standards/lexicon.md", "# Lexicon\n")];
    for n in 0..5 {
        base.push(content(
            &format!("standards/x{n}.md"),
            "See [Lexicon](standards/lexicon.md) and [[standards/lexicon.md|the lexicon]].\n",
        ));
    }
    edit(&w, base).await.expect("the base");

    let rename = || {
        vec![WikiEdit::Rename {
            from: "standards/lexicon.md".to_string(),
            to: "standards/atproto-lexicon.md".to_string(),
        }]
    };
    let reply = propose(&w, rename(), AllowWarnings::NONE)
        .await
        .expect("the rename proposes as asked");
    let Reply::Proposed { id, warnings, repaired, .. } = reply else {
        panic!("unexpected: {reply:?}");
    };
    assert!(warnings.is_empty(), "the repair is no warning: {warnings:?}");
    assert_eq!(repaired.len(), 1, "{repaired:?}");
    assert_eq!(repaired[0].from, "standards/lexicon.md");
    assert_eq!(repaired[0].to, "standards/atproto-lexicon.md");
    assert_eq!(
        repaired[0].pages,
        (0..5)
            .map(|n| format!("standards/x{n}.md"))
            .collect::<Vec<String>>(),
        "the reply names what the vote carries beyond the rename"
    );
    w.execute(Command::Approve { proposal: id, note: None })
        .await
        .expect("approve");

    for n in 0..5 {
        let page = doc(&w, &format!("standards/x{n}.md")).await;
        assert!(
            page.contains("(standards/atproto-lexicon.md)")
                && page.contains("[[standards/atproto-lexicon.md|the lexicon]]"),
            "the link moved with the page: {page}"
        );
    }
    let health = settle(&w, Command::WikiHealth { limit: 0 })
        .await
        .expect("health");
    let Reply::WikiHealth { dangling, dangling_total, .. } = health else {
        panic!("unexpected: {health:?}");
    };
    assert_eq!(dangling_total, 0, "nothing points at the old path: {dangling:?}");
}

/// …and a dry run answers the same report without proposing.
#[tokio::test]
async fn a_dry_run_names_the_links_a_rename_would_repair() {
    let w = spawn_solo();
    edit(
        &w,
        vec![
            content("standards/lexicon.md", "# Lexicon\n"),
            content("standards/x.md", "See [Lexicon](standards/lexicon.md).\n"),
        ],
    )
    .await
    .expect("the base");

    let preview = settle(
        &w,
        Command::WikiEdit {
            edits: vec![WikiEdit::Rename {
                from: "standards/lexicon.md".to_string(),
                to: "standards/atproto-lexicon.md".to_string(),
            }],
            dry_run: true,
            allow_warnings: AllowWarnings::NONE,
            supersedes: None,
            repair_links: true,
        },
    )
    .await
    .expect("a dry run is fine");
    let Reply::WikiPreview { patch, warnings, repaired, .. } = preview else {
        panic!("unexpected: {preview:?}");
    };
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(repaired.len(), 1);
    assert_eq!(repaired[0].pages, vec!["standards/x.md".to_string()]);
    assert!(
        patch.contains("standards/x.md"),
        "the rewrite rides the same patch: {patch}"
    );
    assert_eq!(open_proposals(&w).await, 1, "nothing new was proposed");
}

/// …and `repair_links: false` is the old behaviour WITHOUT the silence:
/// the base in-links refuse the call instead of being stranded.
#[tokio::test]
async fn repair_links_off_refuses_rather_than_stranding_the_links() {
    let w = spawn_solo();
    edit(
        &w,
        vec![
            content("standards/lexicon.md", "# Lexicon\n"),
            content("standards/x.md", "See [Lexicon](standards/lexicon.md).\n"),
        ],
    )
    .await
    .expect("the base");

    let cmd = Command::WikiEdit {
        edits: vec![WikiEdit::Rename {
            from: "standards/lexicon.md".to_string(),
            to: "standards/atproto-lexicon.md".to_string(),
        }],
        dry_run: false,
        allow_warnings: AllowWarnings::NONE,
        supersedes: None,
        repair_links: false,
    };
    let text = match settle(&w, cmd).await {
        Err(e) => e.to_string(),
        Ok(other) => panic!("a stranded link has to be said: {other:?}"),
    };
    assert!(
        text.contains("rename_link: standards/lexicon.md: old path kept by 1 page (standards/x.md)"),
        "names the page it would strand: {text}"
    );
}

/// B3 (G7): an alias that already names another page takes the name from
/// both - the check the agents wrote by hand, now at the call.
#[tokio::test]
async fn a_colliding_alias_warns() {
    let w = spawn_solo();
    edit(
        &w,
        vec![content(
            "organisationen/signal-foundation.md",
            "---\naliases:\n  - \"Signal\"\n---\n# Signal Foundation\n",
        )],
    )
    .await
    .expect("the first page");
    // the graph is built off the actor; a read waits for it
    settle(
        &w,
        Command::WikiResolve {
            name: "Signal".to_string(),
        },
    )
    .await
    .expect("resolves");

    let text = refusal(
        &w,
        vec![content(
            "software/signal.md",
            "---\naliases:\n  - \"Signal\"\n---\n# Signal\n",
        )],
    )
    .await;
    assert!(
        text.contains("alias \"Signal\" already names organisationen/signal-foundation.md"),
        "names the name and the page: {text}"
    );
    assert_eq!(open_proposals(&w).await, 1, "only the first page landed");
}
