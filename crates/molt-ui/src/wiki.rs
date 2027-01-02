//! The Multisig-Wiki design mock's client state machine.
//!
//! UX iteration in front of the real build (`docs_archive/ui/mock_todo.md` story 14):
//! the pane's state — doc tree, open tabs, marked row, edit buffers and the
//! base-vs-working CHANGE SET — lives here instead of fixed `.slint` slots,
//! so rename / drag-move / delete-as-pending-change / per-block diffs are
//! expressible and unit-tested. Still a badged mock: no engine commands, no
//! I/O, nothing leaves the process. The change set is the visual ground for
//! the later "bundle all changes into one voted patch" step.
//!
//! Slint sees only flat row models built from [`Wiki`] (bridge in `lib.rs`);
//! this module stays slint-free so the whole state machine tests headless.

use pulldown_cmark::{Alignment, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use similar::{capture_diff_slices_deadline, Algorithm, DiffOp};

pub type DocId = u32;

/// Test seam for the sync diet (`docs_archive/ui/wiki_pane_performance.md` F4):
/// how often the expensive rebuilds and the draft flush actually ran.
#[cfg(test)]
pub(crate) mod counters {
    use std::cell::Cell;

    thread_local! {
        static DRAFT: Cell<u32> = const { Cell::new(0) };
        static PREVIEW: Cell<u32> = const { Cell::new(0) };
        static FLUSH: Cell<u32> = const { Cell::new(0) };
    }

    pub(crate) fn bump_draft() {
        DRAFT.with(|c| c.set(c.get() + 1));
    }

    pub(crate) fn bump_flush() {
        FLUSH.with(|c| c.set(c.get() + 1));
    }

    pub(crate) fn bump_preview() {
        PREVIEW.with(|c| c.set(c.get() + 1));
    }

    #[cfg(feature = "live-preview")]
    pub(crate) fn draft() -> u32 {
        DRAFT.with(Cell::get)
    }

    #[cfg(feature = "live-preview")]
    pub(crate) fn preview() -> u32 {
        PREVIEW.with(Cell::get)
    }

    /// Draft-flush timers armed (one per window, never one per keystroke).
    #[cfg(feature = "live-preview")]
    pub(crate) fn flush() -> u32 {
        FLUSH.with(Cell::get)
    }

    #[cfg(feature = "live-preview")]
    pub(crate) fn reset() {
        DRAFT.with(|c| c.set(0));
        PREVIEW.with(|c| c.set(0));
        FLUSH.with(|c| c.set(0));
    }
}

/// A document's pending-change state vs the ratified base snapshot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Unchanged,
    Added,
    Modified,
    Deleted,
}

/// One pseudo-rendered markdown block (the pane's render primitive):
/// 0 = h1, 1 = h2+, 2 = paragraph, 3 = bullet, 4 = code, 5 = upload
/// image, 6 = table.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Block {
    pub kind: u8,
    pub text: String,
    /// The same content as inline runs: plain text, or a `.md`-link run
    /// (target kept) — what makes preview links clickable. Concatenated
    /// span text equals `text`. A table carries its runs per cell instead
    /// and leaves this empty.
    pub spans: Vec<Span>,
    /// A table's grid (kind 6 only): the header row first. `text` holds
    /// the rows flattened so the diff sees a changed cell.
    pub rows: Vec<Row>,
}

/// One row of a table block.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Default)]
pub struct Row {
    pub head: bool,
    pub cells: Vec<Cell>,
}

/// One cell of a table block: its own runs, so a link in a cell stays
/// navigation.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Default)]
pub struct Cell {
    pub text: String,
    pub spans: Vec<Span>,
    /// The column's share of the row width, permille; every cell of a
    /// column carries the same value.
    pub frac: u16,
    /// 0 none · 1 left · 2 center · 3 right, from the delimiter row.
    pub align: u8,
}

/// One row of the header INFOBOX (`knowledge_base_scale.md` §4.10): one
/// value of one property. `key` is empty on the continuation rows of a
/// list, so a multi-valued relation reads as one labelled group.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Default)]
pub struct InfoRow {
    /// The property key, shown once per group.
    pub key: String,
    /// The value as a human reads it (a wiki link without its brackets).
    pub value: String,
    /// The document it points at, "" when the value is not a link.
    pub link: String,
    /// Same encoding as [`Block`]'s: 0 unchanged, 1 added, 2 changed,
    /// 3 removed. The header is rendered HERE, so its changes have to
    /// colour here - the prose diff cannot show them.
    pub status: u8,
    /// A `tags` value renders as a coloured pill; this is its hue
    /// (0..359, [`tag_hue`]). `-1` on every other key.
    pub hue: i16,
}

/// The reserved key whose values the viewer renders as pills
/// (`knowledge_base_scale.md` §4.4).
pub const TAG_KEY: &str = "tags";

/// A tag's own colour: FNV-1a over the LOWERCASED tag, folded onto the
/// hue circle. Case-insensitive on purpose - two spellings of one tag
/// must not read as two different things.
pub fn tag_hue(tag: &str) -> u16 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in tag.to_lowercase().bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    u16::try_from(h % 360).unwrap_or(0)
}

/// One inline run of a block: `link` is empty for plain text, else the
/// `.md` target the run points at. `rel` is the predicate the link
/// declared inline (`[[works_at::Acme]]`), empty for a plain one - the
/// preview shows it as a tooltip, never as text.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Span {
    pub text: String,
    pub link: String,
    pub rel: String,
}

impl Block {
    fn new(kind: u8) -> Self {
        Block {
            kind,
            text: String::new(),
            spans: Vec::new(),
            rows: Vec::new(),
        }
    }

    /// Append a run, merging into the previous span when the link target
    /// matches (keeps plain prose as ONE span).
    fn push_run(&mut self, text: &str, link: &str) {
        if text.is_empty() {
            return;
        }
        self.text.push_str(text);
        match self.spans.last_mut() {
            Some(s) if s.link == link => s.text.push_str(text),
            _ => self.spans.push(Span {
                text: text.to_string(),
                link: link.to_string(),
                rel: String::new(),
            }),
        }
    }
}

/// A block's diff verdict in the preview.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BlockStatus {
    Same,
    Added,
    Changed,
    /// A base block the working copy dropped — rendered as a struck ghost.
    Removed,
}

/// The ratified counterpart of a working doc (mock sample data stands in
/// for the chain-backed base until story 14 lands).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct BaseDoc {
    path: String,
    /// The ratified bytes - `None` while this document's content has not
    /// been fetched yet (`knowledge_base_scale.md` §4.10). `Some` vs
    /// `None` is "I hold them" and must never be confused with the
    /// document HAVING a ratified counterpart, which is `base.is_some()`:
    /// reading a missing content as "no base" would paint every unloaded
    /// page as a local addition and propose the whole wiki.
    raw: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Doc {
    pub id: DocId,
    /// Current path, `folder/file.md` or `file.md` (single-level tree).
    pub path: String,
    /// Working markdown source (the edit buffer — persists across switches).
    pub raw: String,
    pub author: String,
    pub ver: String,
    pub when: String,
    base: Option<BaseDoc>,
    deleted: bool,
}

impl Doc {
    pub fn status(&self) -> Status {
        if self.deleted {
            return Status::Deleted;
        }
        match &self.base {
            None => Status::Added,
            Some(b) if b.path != self.path => Status::Modified,
            // not loaded: the member cannot have edited what was never
            // shown, so it is Unchanged by construction - not "unknown"
            Some(BaseDoc { raw: None, .. }) => Status::Unchanged,
            Some(b) if b.raw.as_deref() != Some(self.raw.as_str()) => Status::Modified,
            Some(_) => Status::Unchanged,
        }
    }

    /// Does this document hold its ratified bytes? A local draft has no
    /// base to hold, so it counts as loaded: there is nothing to fetch.
    pub fn loaded(&self) -> bool {
        match &self.base {
            None => true,
            Some(b) => b.raw.is_some(),
        }
    }

    fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    fn folder(&self) -> Option<&str> {
        self.path.rsplit_once('/').map(|(f, _)| f)
    }

    /// `ontology.yaml`: YAML, never a page.
    fn is_schema(&self) -> bool {
        self.path == molt_engine::ONTOLOGY_PATH
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Folder {
    pub name: String,
    pub open: bool,
    /// Created locally (pending change) vs part of the base tree.
    pub added: bool,
}

/// Deepest folder path the tree accepts (files may sit one deeper — the
/// fold's `valid_path` caps full paths at 8 segments).
const MAX_FOLDER_DEPTH: usize = 7;

/// The parent folder path of a folder path (`a/b` → `a`; `a` → root).
fn folder_parent(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(p, _)| p)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowKind {
    Folder,
    File,
}

/// One flat navigator row, in display order.
#[derive(Clone, Debug)]
pub struct NavRow {
    pub kind: RowKind,
    /// File rows only; 0 for folders.
    pub id: DocId,
    /// The folder's LAST path segment (folder rows), or the file's name.
    pub label: String,
    /// Folder rows: the full folder path — the identity every folder verb
    /// addresses. Empty on file rows (their identity is `id`).
    pub path: String,
    /// Tree depth (0 = root level) — drives the indent.
    pub depth: usize,
    pub open: bool,
    pub marked: bool,
    pub status: Status,
    pub renaming: bool,
}

/// One tab-strip row, in OPEN order (close-right/left and ⬅️/➡️ walk this).
#[derive(Clone, Debug)]
pub struct TabRow {
    pub id: DocId,
    pub label: String,
    pub active: bool,
    pub status: Status,
}

/// One recorded user action — the changeset stack's unit. Carries the
/// before-state its LIFO inverse needs and a display label frozen at
/// record time (an action log narrates what happened, not what is).
/// The on-disk draft (`wiki_draft.json` via the engine — WP-D): the
/// whole local layer, so tabs and undo survive a restart too.
#[derive(serde::Serialize, serde::Deserialize)]
struct Draft<'a> {
    // borrowed on the way out (no copy of the held wiki per save), owned
    // on the way back in
    docs: std::borrow::Cow<'a, [Doc]>,
    folders: std::borrow::Cow<'a, [Folder]>,
    tabs: std::borrow::Cow<'a, [DocId]>,
    active: Option<DocId>,
    marked: Option<DocId>,
    next_id: DocId,
    stack: std::borrow::Cow<'a, [Change]>,
    base_rev: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Change {
    Created { id: DocId, label: String },
    CreatedFolder { name: String },
    Renamed { id: DocId, from: String, label: String },
    Moved { id: DocId, from: String, label: String },
    /// A base-backed doc's pending deletion (the `deleted` flag).
    DeletedDoc { id: DocId, label: String },
    /// A locally added doc removed entirely — the snapshot is the undo.
    DeletedAdded { doc: Doc, label: String },
    /// One coalesced run of keystrokes on a doc.
    Edited { id: DocId, before: String, label: String },
    /// A folder rename — every file under it moved along.
    RenamedFolder { from: String, to: String, label: String },
    /// A folder dragged into another folder (or root): its files merged
    /// over and the folder entry ceased. `to: None` means root.
    MovedFolder { from: String, to: Option<String>, ids: Vec<DocId>, was_added: bool, label: String },
    /// A folder entry removed because its delete left nothing referencing
    /// it (base-backed rows survive as pending deletions instead).
    DeletedFolder { name: String, was_added: bool, label: String },
}

/// The kind tag of a [`StackRow`] (drives the panel row's glyph + tone).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChangeKind {
    Created,
    CreatedFolder,
    Renamed,
    Moved,
    Deleted,
    Edited,
}

/// One changeset-panel stack row, oldest first.
#[derive(Clone, Debug)]
pub struct StackRow {
    pub kind: ChangeKind,
    pub label: String,
}

/// The NET pending change set, recomputed from base vs working state (the
/// stack narrates actions; these numbers are what a vote would seal). The
/// EMITTER's own counter, so the panel and the proposal summary can never
/// disagree.
pub use molt_core::wiki_patch::PatchCounts as ChangesetCounts;

/// What the emitter takes: the ratified tree, the tree a vote would seal,
/// and new path -> old path for every move.
type Trees = (
    std::collections::BTreeMap<String, String>,
    std::collections::BTreeMap<String, String>,
    std::collections::BTreeMap<String, String>,
);

pub struct Wiki {
    docs: Vec<Doc>,
    folders: Vec<Folder>,
    /// Open tabs in the order they were opened.
    tabs: Vec<DocId>,
    active: Option<DocId>,
    marked: Option<DocId>,
    /// A marked FOLDER row (exclusive with `marked`) — the target of the
    /// keyboard verbs F2/Enter/Del when a folder was clicked last.
    marked_folder: Option<String>,
    pub editing: bool,
    renaming: Option<DocId>,
    /// A folder row's inline rename (folders have no DocId).
    renaming_folder: Option<String>,
    next_id: DocId,
    /// The changeset stack: every user action, oldest first.
    stack: Vec<Change>,
    /// The engine base's revision (count of applied patches) — rides the
    /// vote payload as the display-only staleness hint
    /// (`shared_memory_real.md` §9.1).
    pub base_rev: u64,
    /// The header keys this republic already uses AS RELATIONS (their
    /// values are links). The ontology is content: what the members
    /// already say outranks anything this program ships with. The declared
    /// predicates live in `ontology.yaml`, members' content as well.
    relation_vocab: Vec<String>,
    /// The two authoring modals' drafts. Transient view state: a document
    /// learns nothing from them until the member presses OK.
    ont: OntologyDraft,
    /// The raw editor's caret, bound to the document it was measured in -
    /// an offset carried over from another tab is stale by construction.
    cursor: Option<(DocId, usize)>,
    /// A vote fired while a changed document's ratified bytes were still
    /// on their way (`knowledge_base_scale.md` §4.10): the changeset it
    /// was fired over. It fires itself when they land.
    vote_pending: Option<Vec<Change>>,
    /// Bumped once per callback by the bridge ([`Wiki::touch`]): the face
    /// sync's "has anything moved at all" key
    /// (`docs_archive/ui/wiki_pane_performance.md` F4).
    gen: u64,
    /// The `+ Datei` picker's rows and needle while it is open.
    files: FilePicker,
    /// Base paths already asked for and not answered yet (§4.10). Without
    /// it every sync re-asks while the bytes are in flight - 45 `wiki_get`
    /// round trips in a 60-interaction flow (F5). `RefCell` because the
    /// face sync only borrows the model.
    in_flight: std::cell::RefCell<std::collections::BTreeSet<String>>,
}

/// The `+ Tag` and "semantic link" modals while they are open.
#[derive(Clone, Debug, Default)]
struct OntologyDraft {
    /// One row per tag input.
    tags: Vec<String>,
    /// The link's display half.
    name: String,
    /// The link's target, a path out of the folded base.
    target: String,
    /// The target list's filter needle.
    filter: String,
    /// The relations switched on.
    on: Vec<String>,
    /// A relation the republic has not used yet, being typed.
    custom: String,
    /// Relations the member added by hand this session. Kept apart from
    /// `on`, or switching one OFF would drop it out of the offer.
    extra: Vec<String>,
    /// The link modal is up. The target list is a scan over the whole
    /// base (10^4..10^5 documents, `knowledge_base_scale.md`), and the
    /// bridge re-syncs after EVERY action - so it is only built while
    /// something is looking at it.
    open: bool,
    /// Write into the front matter instead of the prose. Off by default:
    /// the decision puts a relation in the sentence that asserts it
    /// (`wiki_semantic_gaps.md` §6), and the header is the deliberate
    /// detour for the qualified form, which has no inline shape.
    header: bool,
    /// The qualified relation's extra fields, `key: value, key: value`.
    quals: String,
    /// Why the last commit wrote nothing (a `LINK_ERR_*` code, empty when
    /// it wrote). A code, not a sentence: the language layer renders it.
    error: &'static str,
}

/// The write would leave a header the engine cannot read back.
pub const LINK_ERR_HEADER: &str = "header";
/// The relation already carries a plain value, which qualifiers cannot
/// join without silently converting what the member wrote.
pub const LINK_ERR_QUALIFIED: &str = "qualified";
/// The qualifier line is not `key: value, key: value` of the subset.
pub const LINK_ERR_QUAL_SYNTAX: &str = "qual_syntax";
/// Nowhere in the prose where the link would assert anything (a code
/// block swallows it).
pub const LINK_ERR_BODY: &str = "body";

/// One PERSISTENT file the `+ Datei` picker offers. Built by the bridge
/// from [`molt_core::UploadView`]; `detail` and `glyph` are already
/// rendered, so the model stays free of formatting and language.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilePick {
    pub name: String,
    /// Who shared it - filter material beside the name.
    pub member: String,
    /// [`molt_core::file_kind_label`]'s word; `"Image"` decides the form.
    pub kind: String,
    /// The full sha256 hex - the picker's own address for the row.
    pub checksum: String,
    /// `size · by member`, ready to render.
    pub detail: String,
    pub glyph: String,
}

/// The `+ Datei` picker while it is open (`wiki_files_and_images.md`
/// §3.6). Re-read on every open: a file persisted a minute ago has to
/// show up without a restart.
#[derive(Debug, Default)]
struct FilePicker {
    open: bool,
    /// The republic's persistent files, as the bridge read them.
    rows: Vec<FilePick>,
    /// The rows ARRIVED - an empty list then means an empty republic, not
    /// "still reading", and only then does the modal say so.
    loaded: bool,
    /// Asked for and not answered yet: the face sync runs after every
    /// callback, and without this every one of them would re-read.
    asked: std::cell::Cell<bool>,
    filter: String,
    /// Why the last pick wrote nothing (a `LINK_ERR_*` code).
    error: &'static str,
}

/// How many target rows the link modal offers at once. The list is a
/// picker, not a catalogue: past this the filter is the way to find one.
const MAX_LINK_TARGETS: usize = 200;

/// The relations offered before a republic has invented its own
/// (`wiki_tags_and_semantic_links.md` B6). An agent has no real-world
/// experience: what a document IS and how it relates to the others has
/// to be written down rather than inferred.
pub const RELATIONS: [&str; 12] = [
    "is_a",
    "part_of",
    "has_part",
    "depends_on",
    "causes",
    "defined_by",
    "example_of",
    "opposite_of",
    "related_to",
    "see_also",
    "supersedes",
    "authored_by",
];

impl Wiki {
    // ---- construction -----------------------------------------------------

    #[cfg(test)]
    fn from_base(base: &[(&str, &str, &str, &str, &str)]) -> Self {
        let mut docs = Vec::new();
        let mut folders: Vec<Folder> = Vec::new();
        for (i, (path, author, ver, when, raw)) in base.iter().enumerate() {
            docs.push(Doc {
                id: u32::try_from(i).expect("base fits u32") + 1,
                path: (*path).to_string(),
                raw: (*raw).to_string(),
                author: (*author).to_string(),
                ver: (*ver).to_string(),
                when: (*when).to_string(),
                base: Some(BaseDoc {
                    path: (*path).to_string(),
                    raw: Some((*raw).to_string()),
                }),
                deleted: false,
            });
            if let Some((folder, _)) = path.rsplit_once('/') {
                let mut chain = String::new();
                for seg in folder.split('/') {
                    if !chain.is_empty() {
                        chain.push('/');
                    }
                    chain.push_str(seg);
                    if !folders.iter().any(|f| f.name == chain) {
                        folders.push(Folder {
                            name: chain.clone(),
                            open: true,
                            added: false,
                        });
                    }
                }
            }
        }
        let next_id = u32::try_from(docs.len()).expect("base fits u32") + 1;
        let first = docs.first().map(|d| d.id);
        Wiki {
            docs,
            folders,
            tabs: first.into_iter().collect(),
            active: first,
            marked: first,
            next_id,
            ..Wiki::empty()
        }
    }

    /// The production start: NOTHING — the real base arrives from the
    /// engine read ([`Wiki::set_base`]); until then the honest empty
    /// state shows (`shared_memory_real.md`: the founding baseline is the
    /// empty tree).
    pub fn empty() -> Self {
        Wiki {
            docs: Vec::new(),
            folders: Vec::new(),
            tabs: Vec::new(),
            active: None,
            marked: None,
            marked_folder: None,
            editing: false,
            renaming: None,
            renaming_folder: None,
            next_id: 1,
            stack: Vec::new(),
            base_rev: 0,
            ont: OntologyDraft::default(),
            relation_vocab: Vec::new(),
            cursor: None,
            vote_pending: None,
            gen: 0,
            files: FilePicker::default(),
            in_flight: std::cell::RefCell::new(std::collections::BTreeSet::new()),
        }
    }

    /// The model moved. The bridge calls this once per callback - every
    /// wiki verb is a mutation by construction, and one choke point
    /// cannot be forgotten the way sixty verbs can
    /// (`docs_archive/ui/wiki_pane_performance.md` F4).
    pub fn touch(&mut self) {
        self.gen = self.gen.wrapping_add(1);
    }

    /// What [`Wiki::touch`] counts: an unmoved value means nothing has
    /// happened since the last sync read it.
    pub fn generation(&self) -> u64 {
        self.gen
    }

    /// Everything the pane derives from the ACTIVE document - the block
    /// view, the infobox and the link list. A sync whose key stands still
    /// rebuilds none of them (F4).
    pub fn face_key(&self) -> Option<(DocId, u64)> {
        use std::hash::{Hash, Hasher};
        let d = self.active()?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        d.path.hash(&mut h);
        d.raw.hash(&mut h);
        d.deleted.hash(&mut h);
        match &d.base {
            None => 0u8.hash(&mut h),
            Some(b) => {
                1u8.hash(&mut h);
                b.path.hash(&mut h);
                b.raw.hash(&mut h);
            }
        }
        Some((d.id, h.finish()))
    }

    /// The folded engine base lands (`shared_memory_real.md` WP-C): every
    /// base doc updates or appears, docs whose base vanished leave —
    /// UNLESS local work sits on them. Local edits are the member's and
    /// are never dropped: an edited doc keeps its raw (recolored against
    /// the new base), an edited doc whose base vanished turns Added. Ids
    /// stay stable (nav marks, tabs and the undo stack hang off them).
    pub fn set_base(&mut self, base: &[(String, Option<String>)], rev: u64) {
        // content is cached per REVISION: a base that moved may have moved
        // this document too, so held bytes are dropped and re-fetched
        let moved = self.base_rev != rev;
        self.base_rev = rev;
        if moved {
            // the bytes in flight belong to the old revision: whatever
            // lands is stale, and every path is askable again (F5)
            self.in_flight.get_mut().clear();
        }
        // one pass over the docs instead of a scan per base path: the
        // first doc on each base path, and the paths local drafts occupy.
        // Neither moves below - a base path is only rewritten to itself,
        // and docs are only appended.
        let mut by_base: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut drafts: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (i, d) in self.docs.iter().enumerate() {
            match &d.base {
                Some(b) => {
                    by_base.entry(b.path.clone()).or_insert(i);
                }
                None => {
                    drafts.insert(d.path.clone());
                }
            }
        }
        for (path, content) in base {
            if let Some(d) = by_base.get(path).and_then(|&i| self.docs.get_mut(i)) {
                let unedited = d.status() == Status::Unchanged;
                let kept = if moved {
                    content.clone()
                } else {
                    // the base stood still: whatever we already hold is
                    // still what the members ratified
                    content.clone().or_else(|| d.base.as_ref().and_then(|b| b.raw.clone()))
                };
                d.base = Some(BaseDoc {
                    path: path.clone(),
                    raw: kept.clone(),
                });
                if unedited {
                    // no local work — follow the base (path and content)
                    d.path = path.clone();
                    if let Some(raw) = kept {
                        d.raw = raw;
                    }
                    d.deleted = false;
                }
                continue;
            }
            // hands off a LOCAL draft occupying the same path: the draft
            // stays visible as Added next to nothing — the member decides
            // (rescue/rework), the base doc appears once the paths differ.
            // Deliberately NOT a silent overwrite of local work.
            if drafts.contains(path) {
                continue;
            }
            let id = self.next_id;
            self.next_id += 1;
            by_base.insert(path.clone(), self.docs.len());
            self.docs.push(Doc {
                id,
                path: path.clone(),
                raw: content.clone().unwrap_or_default(),
                author: String::new(),
                ver: String::new(),
                when: String::new(),
                base: Some(BaseDoc {
                    path: path.clone(),
                    raw: content.clone(),
                }),
                deleted: false,
            });
        }
        // docs whose base vanished: unedited ones leave (tabs closed),
        // edited ones stay as ADDED — their content is new against this
        // base and must not be lost
        let live: std::collections::HashSet<&str> = base.iter().map(|(p, _)| p.as_str()).collect();
        let gone: Vec<(DocId, bool)> = self
            .docs
            .iter()
            .filter(|d| d.base.as_ref().is_some_and(|b| !live.contains(b.path.as_str())))
            .map(|d| (d.id, d.status() == Status::Unchanged || d.deleted))
            .collect();
        for (id, remove) in gone {
            if remove {
                self.close_tab(id);
                if self.marked == Some(id) {
                    self.marked = None;
                }
                self.docs.retain(|d| d.id != id);
            } else if let Some(d) = self.doc_mut(id) {
                d.base = None; // edited content survives as Added
            }
        }
        // folders follow the surviving docs — the whole ancestor chain
        // (each distinct folder once, in first-seen order)
        let mut seen = std::collections::HashSet::new();
        for (path, _) in base {
            if let Some((folder, _)) = path.rsplit_once('/') {
                if seen.insert(folder) {
                    self.ensure_folder_chain(folder, false);
                }
            }
        }
        let keep: Vec<String> = self
            .folders
            .iter()
            .filter(|f| {
                let prefix = format!("{}/", f.name);
                f.added
                    || self.docs.iter().any(|d| d.path.starts_with(&prefix))
                    // an added EMPTY subfolder keeps its ancestors alive too
                    || self
                        .folders
                        .iter()
                        .any(|g| g.added && g.name.starts_with(&prefix))
            })
            .map(|f| f.name.clone())
            .collect();
        self.folders.retain(|f| keep.contains(&f.name));
        if let Some(m) = &self.marked_folder {
            if !self.folders.iter().any(|f| f.name == *m) {
                self.marked_folder = None;
            }
        }
    }

    /// The sample base — a TEST FIXTURE only since the real fold landed
    /// (production starts [`Wiki::empty`] and rebases on the engine read).
    #[cfg(test)]
    pub fn sample() -> Self {
        Wiki::from_base(&[
            ("charter.md", "petra", "v12", "3 d",
             "# Charter\n\nWhat we agreed to at the founding - the purpose, the rule, and the habits that keep four people one republic.\n\n## Purpose\n\nPool funds, share knowledge and act as one signer where a single person would be a single point of failure.\n\n## Consensus\n\n- Every gated change needs 3 of 4 signatures - no exceptions, not even for the founder.\n- Proposals live in chat until sealed; only sealed changes are canon.\n\n## Habits\n\n- Quarterly recovery drill (see [runbooks](runbooks/node-recovery.md)).\n- Decisions get a dated file under decisions/ - if it is not written down, it was not decided.\n\nSee also [treasury](decisions/2026-07-02-treasury.md) and [glossary](glossary.md)."),
            ("decisions/2026-06-14-relay.md", "walter", "v4", "1 m",
             "# Decision: paid SMP relay\n\nFree relays kept dropping our queues under load. We now rent a dedicated relay and pin its certificate.\n\n## Options weighed\n\n- Stay on public relays - free, but no uptime promise.\n- Self-host - full control, but one member becomes ops.\n- Rent + cert-pin - chosen: predictable, and no single admin.\n\n```\nrelay = \"smp://u2Fq…@relay.example:5223\"  # pinned, see vault\n```\n\nRevisit when the second-relay story lands (see [recovery](runbooks/node-recovery.md))."),
            ("decisions/2026-07-02-treasury.md", "mara", "v3", "2 w",
             "# Decision: treasury policy\n\nRules for spending from the shared wallet, sealed 3-of-4 on 2026-07-02 (see [charter](charter.md)).\n\n- Transfers above 5 XMR need a written purpose in the proposal text.\n- Recurring costs (relay, domain) are pre-approved up to 3 XMR per quarter.\n- Bounties are paid out only after the claim is marked done."),
            ("guides/onboarding-guide.md", "petra", "v9", "5 d",
             "# Onboarding guide\n\nThe path from invite link to first signed proposal, for the next member.\n\n- Read [charter.md](charter.md) first - it is short on purpose.\n- Work through the MLS & SMP reading list, messaging layer first.\n- Run the recovery drill once with a buddy before you hold real shares (see [glossary](glossary.md), [recovery](runbooks/node-recovery.md))."),
            ("runbooks/node-recovery.md", "walter", "v6", "1 w",
             "# Node recovery\n\nTotal-loss restore, tested at every quarterly drill. Budget an hour.\n\n- Restore from your seed phrase - it derives every key you had.\n- Re-adopt the queue credentials from the last clean-close backup.\n- Verify the chain before your first send; a red check means stop (see [charter](charter.md)).\n\n```\ndrill log 2026-06: petra 41 min · jonas 58 min (stuck at re-adopt)\n```"),
            ("glossary.md", "mara", "v17", "1 d",
             "# Glossary\n\nThe words we keep using, pinned down once (see [charter](charter.md)).\n\n- Ritual - the founding ceremony that seals the roster; nothing touches disk before the seal.\n- Seal - the moment a proposal reaches the threshold and becomes canon.\n- Threshold - our 3-of-4 rule: three signatures make a change real.\n- Patch - one gated change on the chain, like a commit."),
        ])
    }

    // ---- lookups ----------------------------------------------------------

    fn doc(&self, id: DocId) -> Option<&Doc> {
        self.docs.iter().find(|d| d.id == id)
    }

    fn doc_mut(&mut self, id: DocId) -> Option<&mut Doc> {
        self.docs.iter_mut().find(|d| d.id == id)
    }

    pub fn active(&self) -> Option<&Doc> {
        self.active.and_then(|id| self.doc(id))
    }

    #[cfg(test)]
    pub fn marked(&self) -> Option<DocId> {
        self.marked
    }

    pub fn active_id(&self) -> Option<DocId> {
        self.active
    }

    /// (added, modified, deleted) doc counts — the pending change set
    /// (test seam; the UI reads [`Wiki::changeset_counts`]).
    #[cfg(test)]
    pub fn change_counts(&self) -> (usize, usize, usize) {
        let mut c = (0, 0, 0);
        for d in &self.docs {
            match d.status() {
                Status::Added => c.0 += 1,
                Status::Modified => c.1 += 1,
                Status::Deleted => c.2 += 1,
                Status::Unchanged => {}
            }
        }
        c
    }

    // ---- navigator rows ---------------------------------------------------

    /// Display order, recursively per level: subfolders alphabetically
    /// (each with its subtree when open), then the level's files
    /// alphabetically. Deleted files stay listed (struck) — they are
    /// pending changes, not gone. A closed folder hides its whole subtree.
    pub fn nav_rows(&self) -> Vec<NavRow> {
        let mut files: std::collections::HashMap<Option<&str>, Vec<&Doc>> = std::collections::HashMap::new();
        for d in &self.docs {
            files.entry(d.folder()).or_default().push(d);
        }
        for v in files.values_mut() {
            v.sort_by(|a, b| a.name().cmp(b.name()));
        }
        let mut rows = Vec::new();
        self.push_level(None, 0, &files, &mut rows);
        for d in files.get(&None).into_iter().flatten() {
            rows.push(self.file_row(d, 0));
        }
        rows
    }

    fn push_level(
        &self,
        parent: Option<&str>,
        depth: usize,
        files: &std::collections::HashMap<Option<&str>, Vec<&Doc>>,
        rows: &mut Vec<NavRow>,
    ) {
        let mut children: Vec<&Folder> = self
            .folders
            .iter()
            .filter(|f| match folder_parent(&f.name) {
                p if p == parent => true,
                // an ORPHAN (its parent entry vanished) surfaces at root —
                // invisible rows that still occupy their name are worse
                Some(p) if parent.is_none() => !self.folders.iter().any(|o| o.name == p),
                _ => false,
            })
            .collect();
        children.sort_by(|a, b| a.name.cmp(&b.name));
        for f in children {
            let label = f
                .name
                .rsplit('/')
                .next()
                .unwrap_or(&f.name)
                .to_string();
            rows.push(NavRow {
                kind: RowKind::Folder,
                id: 0,
                label,
                path: f.name.clone(),
                depth,
                open: f.open,
                marked: self.marked_folder.as_deref() == Some(f.name.as_str()),
                status: if f.added { Status::Added } else { Status::Unchanged },
                renaming: self.renaming_folder.as_deref() == Some(f.name.as_str()),
            });
            if f.open {
                self.push_level(Some(&f.name), depth + 1, files, rows);
                for d in files.get(&Some(f.name.as_str())).into_iter().flatten() {
                    rows.push(self.file_row(d, depth + 1));
                }
            }
        }
    }

    fn file_row(&self, d: &Doc, depth: usize) -> NavRow {
        NavRow {
            kind: RowKind::File,
            id: d.id,
            label: d.name().to_string(),
            path: String::new(),
            depth,
            open: false,
            marked: self.marked == Some(d.id),
            status: d.status(),
            renaming: self.renaming == Some(d.id),
        }
    }

    // ---- tabs -------------------------------------------------------------

    pub fn tab_rows(&self) -> Vec<TabRow> {
        self.tabs
            .iter()
            .filter_map(|id| self.doc(*id))
            .map(|d| TabRow {
                id: d.id,
                label: d.name().to_string(),
                active: self.active == Some(d.id),
                status: d.status(),
            })
            .collect()
    }

    /// Focus an open tab (tab-strip click). No tab is opened or marked.
    pub fn focus(&mut self, id: DocId) {
        if self.tabs.contains(&id) {
            self.active = Some(id);
            self.editing = false;
            self.renaming = None;
        }
    }

    /// Close one tab. Closing the active one focuses its RIGHT neighbor in
    /// the strip, else the left one, else the empty state.
    pub fn close_tab(&mut self, id: DocId) {
        let Some(pos) = self.tabs.iter().position(|t| *t == id) else {
            return;
        };
        self.tabs.remove(pos);
        if self.active == Some(id) {
            self.active = self
                .tabs
                .get(pos)
                .or_else(|| self.tabs.get(pos.wrapping_sub(1)))
                .copied();
            self.editing = false;
        }
    }

    /// Ctrl+W.
    pub fn close_active(&mut self) {
        if let Some(id) = self.active {
            self.close_tab(id);
        }
    }

    pub fn close_all(&mut self) {
        self.tabs.clear();
        self.active = None;
        self.editing = false;
    }

    /// Close every tab RIGHT of `id` in the strip. The active tab moves to
    /// `id` if it was among the closed.
    pub fn close_right_of(&mut self, id: DocId) {
        let Some(pos) = self.tabs.iter().position(|t| *t == id) else {
            return;
        };
        let closed: Vec<DocId> = self.tabs.split_off(pos + 1);
        if self.active.is_some_and(|a| closed.contains(&a)) {
            self.active = Some(id);
            self.editing = false;
        }
    }

    /// Close every tab LEFT of `id` in the strip.
    pub fn close_left_of(&mut self, id: DocId) {
        let Some(pos) = self.tabs.iter().position(|t| *t == id) else {
            return;
        };
        let closed: Vec<DocId> = self.tabs.drain(..pos).collect();
        if self.active.is_some_and(|a| closed.contains(&a)) {
            self.active = Some(id);
            self.editing = false;
        }
    }

    /// ⬅️/➡️ — walk the OPEN TABS in strip order, wrapping. Leaves the
    /// navigator mark behind (that is what arms 🎯).
    pub fn step_tab(&mut self, delta: i32) {
        let Some(a) = self.active else { return };
        let Some(pos) = self.tabs.iter().position(|t| *t == a) else {
            return;
        };
        let n = self.tabs.len();
        if n < 2 {
            return;
        }
        let next = (pos as i64 + i64::from(delta)).rem_euclid(n as i64) as usize;
        self.active = Some(self.tabs[next]);
        self.editing = false;
    }

    // ---- navigator actions ------------------------------------------------

    /// Right-click / keyboard: MARK only — nothing opens.
    pub fn mark(&mut self, id: DocId) {
        if self.doc(id).is_some() {
            self.marked = Some(id);
            self.marked_folder = None;
            self.renaming = None;
        }
    }

    /// A folder row's click marks it — exclusively with the file mark, so
    /// the keyboard verbs have ONE target.
    pub fn mark_folder(&mut self, path: &str) {
        if self.folders.iter().any(|f| f.name == path) {
            self.marked_folder = Some(path.to_string());
            self.marked = None;
        }
    }

    /// F2: inline-rename whatever is marked.
    pub fn rename_marked(&mut self) {
        if let Some(f) = self.marked_folder.clone() {
            self.rename_folder_start(&f);
        } else if let Some(id) = self.marked {
            self.rename_start(id);
        }
    }

    /// Enter: open the marked file, or fold/unfold the marked folder.
    pub fn open_marked(&mut self) {
        if let Some(f) = self.marked_folder.clone() {
            self.toggle_folder(&f);
        } else if let Some(id) = self.marked {
            self.open(id);
        }
    }

    /// Del / toolbar 🗑️: delete the marked file or folder (subtree).
    pub fn delete_marked(&mut self) {
        if let Some(f) = self.marked_folder.clone() {
            self.delete_folder(&f);
        } else if let Some(id) = self.marked {
            self.delete(id);
        }
    }

    /// Any mark set — arms the keyboard verbs and the toolbar delete.
    pub fn has_marked(&self) -> bool {
        self.marked.is_some() || self.marked_folder.is_some()
    }

    /// Open route (click / Enter / menu-Open): mark + open as tab +
    /// focus. A deleted doc no longer opens.
    pub fn open(&mut self, id: DocId) {
        let Some(d) = self.doc(id) else { return };
        if d.deleted {
            return;
        }
        self.marked = Some(id);
        if !self.tabs.contains(&id) {
            self.tabs.push(id);
        }
        self.active = Some(id);
        self.editing = false;
        self.renaming = None;
    }

    /// Serialize the LOCAL state worth surviving a restart
    /// (`shared_memory_real.md` WP-D): docs, folders, tabs/selection, the
    /// undo stack and the base revision. Returns "" when there is nothing
    /// local (clean tree, no tabs) — the caller then REMOVES the file.
    pub fn to_draft(&self) -> String {
        #[cfg(test)]
        counters::bump_draft();
        let clean = self.stack.is_empty()
            && self.tabs.is_empty()
            && self.docs.iter().all(|d| d.status() == Status::Unchanged);
        if clean {
            return String::new();
        }
        let draft = Draft {
            docs: std::borrow::Cow::Borrowed(&self.docs),
            folders: std::borrow::Cow::Borrowed(&self.folders),
            tabs: std::borrow::Cow::Borrowed(&self.tabs),
            active: self.active,
            marked: self.marked,
            next_id: self.next_id,
            stack: std::borrow::Cow::Borrowed(&self.stack),
            base_rev: self.base_rev,
        };
        serde_json::to_string(&draft).unwrap_or_default()
    }

    /// Restore a stored draft ("" or unparseable = no-op, `false`). The
    /// caller rebases with [`Wiki::set_base`] right after, so a base that
    /// moved while the app was closed reconciles exactly like a live move.
    pub fn restore_draft(&mut self, draft: &str) -> bool {
        if draft.is_empty() {
            return false;
        }
        let Ok(d) = serde_json::from_str::<Draft>(draft) else {
            return false;
        };
        self.docs = d.docs.into_owned();
        self.folders = d.folders.into_owned();
        self.tabs = d.tabs.into_owned();
        self.active = d.active;
        self.marked = d.marked;
        self.next_id = d.next_id;
        self.stack = d.stack.into_owned();
        self.base_rev = d.base_rev;
        self.editing = false;
        self.renaming = None;
        self.in_flight.get_mut().clear();
        true
    }

    /// RESCUE a declined/superseded proposal's patch into the local
    /// working copy (`shared_memory_real.md` §4): best-effort PER FILE —
    /// strict within each file (local work is never clobbered; a file
    /// whose base diverged is skipped), honest about the rest. Records
    /// real stack entries via the normal verbs, so the changeset panel
    /// shows and the next vote carries the rescued work. Returns
    /// `(applied, skipped)` file counts.
    pub fn rescue_patch(&mut self, patch: &str) -> (usize, usize) {
        let files = molt_core::wiki_fold::parse_patch(patch);
        let mut applied = 0usize;
        let mut skipped = 0usize;
        for f in &files {
            if self.rescue_file(f) {
                applied += 1;
            } else {
                skipped += 1;
            }
        }
        (applied, skipped)
    }

    fn rescue_file(&mut self, f: &molt_core::wiki_fold::PatchFile) -> bool {
        use molt_core::wiki_fold::apply_hunks;
        if f.added {
            // a fresh file: only onto a free path the FOLD would accept —
            // a deeper/hostile path would re-propose straight into VOID
            if !molt_core::wiki_fold::nameable(&f.new_path) {
                return false;
            }
            if self.docs.iter().any(|d| d.path == f.new_path && !d.deleted) {
                return false;
            }
            let Ok(content) = apply_hunks("", &f.hunks) else {
                return false;
            };
            let id = self.next_id;
            self.next_id += 1;
            let label = f.new_path.rsplit('/').next().unwrap_or(&f.new_path).to_string();
            if let Some((folder, _)) = f.new_path.rsplit_once('/') {
                let folder = folder.to_string();
                for name in self.ensure_folder_chain(&folder, true) {
                    self.stack.push(Change::CreatedFolder { name });
                }
            }
            self.docs.push(Doc {
                id,
                path: f.new_path.clone(),
                raw: content,
                author: "you".to_string(),
                ver: "draft".to_string(),
                when: "now".to_string(),
                base: None,
                deleted: false,
            });
            self.stack.push(Change::Created { id, label });
            return true;
        }
        let Some(d) = self
            .docs
            .iter()
            .find(|d| d.path == f.old_path && !d.deleted)
        else {
            return false;
        };
        let id = d.id;
        if f.deleted {
            // delete only what matches the patch exactly — a diverged or
            // edited file is the member's, not the patch's, to remove
            let matches = apply_hunks(&d.raw, &f.hunks).is_ok_and(|left| left.is_empty());
            if !matches {
                return false;
            }
            self.delete(id);
            return true;
        }
        let Ok(content) = apply_hunks(&d.raw, &f.hunks) else {
            return false;
        };
        if content != d.raw {
            self.set_raw(id, &content);
        }
        if f.renamed && f.new_path != f.old_path {
            // renames go through the normal verb (same-folder only — the
            // wiki's rename edits the basename; a cross-folder move that
            // no longer fits is the member's call to redo by hand)
            let same_folder = f.old_path.rsplit_once('/').map(|(a, _)| a)
                == f.new_path.rsplit_once('/').map(|(a, _)| a);
            let free = !self.docs.iter().any(|d| d.path == f.new_path && !d.deleted);
            if same_folder && free {
                let name = f
                    .new_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&f.new_path)
                    .trim_end_matches(".md");
                let _ = self.rename_commit(id, name);
            }
        }
        true
    }

    /// A discussion on a new or removed page must never jump to a namesake.
    pub fn open_existing(&mut self, path: &str) -> bool {
        let Some(id) = self
            .docs
            .iter()
            .find(|d| !d.deleted && d.path == path)
            .map(|d| d.id)
        else {
            return false;
        };
        self.open(id);
        true
    }

    /// Open the doc a preview link names: exact path first, then the
    /// unique basename (hand-written links often skip the folder).
    /// Deleted docs and unknown or ambiguous targets stay put; `false`
    /// reports the miss.
    pub fn open_link(&mut self, target: &str) -> bool {
        let t = target.trim_start_matches("./");
        let id = match self.docs.iter().find(|d| !d.deleted && d.path == t) {
            Some(d) => Some(d.id),
            None => {
                // …and the readable `[[Name]]` form, which carries no
                // extension: a bare name matches the stem too
                let mut hits = self.docs.iter().filter(|d| {
                    !d.deleted
                        && (d.name() == t || d.name().strip_suffix(".md") == Some(t))
                });
                match (hits.next(), hits.next()) {
                    (Some(d), None) => Some(d.id),
                    _ => None,
                }
            }
        };
        let Some(id) = id else { return false };
        self.open(id);
        true
    }

    /// 🎯 — re-align the navigator with the active tab: mark it, unfold
    /// its folder, and say WHERE it is - the row's index in
    /// [`Wiki::nav_rows`], so the navigator can scroll to it (a row below
    /// the fold was "revealed" invisibly before).
    pub fn reveal(&mut self) -> Option<usize> {
        let a = self.active?;
        let folder = self.doc(a).and_then(|d| d.folder().map(String::from));
        if let Some(f) = folder {
            self.open_chain(&f); // ancestors too, or the row stays hidden
        }
        self.marked = Some(a);
        self.nav_rows().iter().position(|r| r.kind == RowKind::File && r.id == a)
    }

    /// Insert every missing ancestor of `folder` (a deep path needs its
    /// whole chain of rows, not only the direct parent). Returns the paths
    /// it actually created, shallowest first — a rescue records them as
    /// stack entries so undo can take them back.
    fn ensure_folder_chain(&mut self, folder: &str, added: bool) -> Vec<String> {
        let mut created = Vec::new();
        let mut path = String::new();
        for seg in folder.split('/') {
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(seg);
            if !self.folders.iter().any(|f| f.name == path) {
                self.folders.push(Folder {
                    name: path.clone(),
                    // a folder the base brings starts CLOSED - the tree is
                    // a place to look things up, not a wall of 130 rows;
                    // one the member just made is where they are working
                    open: added,
                    added,
                });
                created.push(path.clone());
            }
        }
        created
    }

    pub fn toggle_folder(&mut self, name: &str) {
        if let Some(f) = self.folders.iter_mut().find(|f| f.name == name) {
            f.open = !f.open;
        }
    }

    pub fn set_all_folders(&mut self, open: bool) {
        for f in &mut self.folders {
            f.open = open;
        }
    }

    /// New file: `untitled-N.md` (first free N), created next to the marked
    /// file's folder (root otherwise), opened and put into rename mode.
    pub fn new_file(&mut self) -> DocId {
        let folder = self
            .marked
            .and_then(|m| self.doc(m))
            .and_then(|d| d.folder().map(String::from));
        self.new_file_at(folder)
    }

    /// New file directly inside `folder` (the folder row's menu); the
    /// folder unfolds so the rename row is visible.
    pub fn new_file_in(&mut self, folder: &str) -> DocId {
        let known = self.folders.iter().any(|f| f.name == folder);
        if known {
            self.open_chain(folder);
        }
        self.new_file_at(known.then(|| folder.to_string()))
    }

    /// Unfold `path` and every ancestor — a rename/new row must be visible.
    fn open_chain(&mut self, path: &str) {
        let mut chain = String::new();
        for seg in path.split('/') {
            if !chain.is_empty() {
                chain.push('/');
            }
            chain.push_str(seg);
            if let Some(f) = self.folders.iter_mut().find(|f| f.name == chain) {
                f.open = true;
            }
        }
    }

    fn new_file_at(&mut self, folder: Option<String>) -> DocId {
        let mut n = 1;
        let name = loop {
            let candidate = format!("untitled-{n}.md");
            let path = match &folder {
                Some(f) => format!("{f}/{candidate}"),
                None => candidate.clone(),
            };
            if !self.docs.iter().any(|d| d.path == path) {
                break path;
            }
            n += 1;
        };
        let id = self.next_id;
        self.next_id += 1;
        let title = name
            .rsplit('/')
            .next()
            .unwrap_or(&name)
            .trim_end_matches(".md")
            .to_string();
        let label = name.rsplit('/').next().unwrap_or(&name).to_string();
        self.docs.push(Doc {
            id,
            path: name,
            raw: format!("# {title}\n\nA fresh page. Use Edit to write it."),
            author: "you".to_string(),
            ver: "draft".to_string(),
            when: "now".to_string(),
            base: None,
            deleted: false,
        });
        self.stack.push(Change::Created { id, label });
        self.open(id);
        self.renaming = Some(id);
        self.renaming_folder = None;
        id
    }

    /// New folder: `new-folder-N`, a local pending change.
    pub fn new_folder(&mut self) -> String {
        self.add_folder(None)
    }

    fn add_folder(&mut self, parent: Option<&str>) -> String {
        let stem = parent.map(|p| format!("{p}/")).unwrap_or_default();
        let mut n = 1;
        let name = loop {
            let candidate = format!("{stem}new-folder-{n}");
            if !self.folders.iter().any(|f| f.name == candidate) {
                break candidate;
            }
            n += 1;
        };
        self.folders.push(Folder {
            name: name.clone(),
            open: true,
            added: true,
        });
        self.stack.push(Change::CreatedFolder { name: name.clone() });
        self.renaming = None;
        self.renaming_folder = Some(name.clone());
        name
    }

    /// New folder INSIDE `parent` (the folder row's menu) — same naming,
    /// rename mode, and stack entry as the toolbar's root variant.
    pub fn new_folder_in(&mut self, parent: &str) -> Result<String, String> {
        if !self.folders.iter().any(|f| f.name == parent) {
            return Err("unknown folder".to_string());
        }
        if parent.split('/').count() >= MAX_FOLDER_DEPTH {
            return Err("too deep".to_string());
        }
        let name = self.add_folder(Some(parent));
        self.open_chain(parent);
        Ok(name)
    }

    pub fn renaming(&self) -> Option<DocId> {
        self.renaming
    }

    pub fn rename_start(&mut self, id: DocId) {
        if self.doc(id).is_some_and(|d| !d.deleted && !d.is_schema()) {
            self.renaming = Some(id);
            self.marked = Some(id);
        }
    }

    pub fn rename_cancel(&mut self) {
        self.renaming = None;
        self.renaming_folder = None;
    }

    pub fn renaming_folder(&self) -> Option<&str> {
        self.renaming_folder.as_deref()
    }

    pub fn rename_folder_start(&mut self, name: &str) {
        if self.folders.iter().any(|f| f.name == name) {
            self.renaming = None;
            self.renaming_folder = Some(name.to_string());
        }
    }

    /// Commit a folder rename: the typed name replaces the LAST segment;
    /// every file and child folder under it moves along (doc statuses turn
    /// Modified — the rename IS the pending change).
    pub fn rename_folder_commit(&mut self, old: &str, new_name: &str) -> Result<(), String> {
        self.renaming_folder = None;
        let seg = new_name.trim().trim_matches('/').to_string();
        if seg.is_empty() {
            return Err("empty name".to_string());
        }
        if seg.contains('/') {
            return Err("no path separators".to_string());
        }
        let name = match folder_parent(old) {
            Some(parent) => format!("{parent}/{seg}"),
            None => seg,
        };
        if name == old {
            return Ok(());
        }
        if !molt_core::wiki_fold::nameable(name.rsplit('/').next().unwrap_or(&name)) {
            return Err("name not allowed".to_string());
        }
        if !self.folders.iter().any(|f| f.name == old) {
            return Err("unknown folder".to_string());
        }
        self.rewrite_folder_path(old, &name)?;
        self.stack.push(Change::RenamedFolder {
            from: old.to_string(),
            label: format!("{old}/ → {name}/"),
            to: name,
        });
        Ok(())
    }

    /// Move a whole folder (subtree included) to `new` — the shared core of
    /// rename, drag-under and move-to-root. All-or-nothing on collisions.
    fn rewrite_folder_path(&mut self, old: &str, new: &str) -> Result<(), String> {
        if self.folders.iter().any(|f| f.name == new) {
            return Err("name already taken".to_string());
        }
        let prefix = format!("{old}/");
        // depth guard: the deepest moved element must stay inside the cap
        let deepest_folder = self
            .folders
            .iter()
            .filter(|f| f.name == old || f.name.starts_with(&prefix))
            .map(|f| f.name.split('/').count())
            .max()
            .unwrap_or(0);
        let moved_depth = deepest_folder - old.split('/').count() + new.split('/').count();
        if moved_depth > MAX_FOLDER_DEPTH {
            return Err("too deep".to_string());
        }
        // doc collision check (all-or-nothing)
        for d in &self.docs {
            if let Some(rest) = d.path.strip_prefix(&prefix) {
                let to = format!("{new}/{rest}");
                if self
                    .docs
                    .iter()
                    .any(|o| !o.path.starts_with(&prefix) && o.path == to)
                {
                    return Err("name already taken".to_string());
                }
            }
        }
        for d in &mut self.docs {
            let rest = d.path.strip_prefix(&prefix).map(String::from);
            if let Some(rest) = rest {
                d.path = format!("{new}/{rest}");
            }
        }
        for f in &mut self.folders {
            if f.name == old {
                f.name = new.to_string();
            } else if let Some(rest) = f.name.strip_prefix(&prefix).map(String::from) {
                f.name = format!("{new}/{rest}");
            }
        }
        if self.renaming_folder.as_deref() == Some(old) {
            self.renaming_folder = None;
        }
        if let Some(m) = &self.marked_folder {
            if m == old {
                self.marked_folder = Some(new.to_string());
            } else if let Some(rest) = m.strip_prefix(&prefix) {
                self.marked_folder = Some(format!("{new}/{rest}"));
            }
        }
        Ok(())
    }

    /// Commit a rename of the file's NAME (folder stays). Empty names and
    /// path collisions are refused; `.md` is appended when missing.
    pub fn rename_commit(&mut self, id: DocId, new_name: &str) -> Result<(), String> {
        self.renaming = None;
        let name = new_name.trim().trim_matches('/');
        if name.is_empty() {
            return Err("empty name".to_string());
        }
        let name = if name.ends_with(".md") {
            name.to_string()
        } else {
            format!("{name}.md")
        };
        let Some(d) = self.doc(id) else {
            return Err("unknown file".to_string());
        };
        if d.is_schema() {
            return Err("the schema keeps its path".to_string());
        }
        let path = match d.folder() {
            Some(f) => format!("{f}/{name}"),
            None => name,
        };
        let last = path.rsplit('/').next().unwrap_or(&path);
        if path != d.path && !molt_core::wiki_fold::nameable(last) {
            return Err("name not allowed".to_string());
        }
        if self.docs.iter().any(|o| o.id != id && o.path == path) {
            return Err("name already taken".to_string());
        }
        if let Some(d) = self.doc_mut(id) {
            if d.path != path {
                let from = d.path.clone();
                let from_name = from.rsplit('/').next().unwrap_or(&from).to_string();
                let to_name = path.rsplit('/').next().unwrap_or(&path).to_string();
                d.path = path;
                self.stack.push(Change::Renamed {
                    id,
                    from,
                    label: format!("{from_name} → {to_name}"),
                });
            }
        }
        Ok(())
    }

    /// Drag-move a file into `folder` (`None` = root). Same-name collisions
    /// are refused; deleted files do not move.
    pub fn move_to(&mut self, id: DocId, folder: Option<&str>) -> Result<(), String> {
        let Some(d) = self.doc(id) else {
            return Err("unknown file".to_string());
        };
        if d.deleted {
            return Err("deleted".to_string());
        }
        if d.is_schema() {
            return Err("the schema keeps its path".to_string());
        }
        if let Some(f) = folder {
            if !self.folders.iter().any(|x| x.name == f) {
                return Err("unknown folder".to_string());
            }
        }
        let name = d.name().to_string();
        let path = match folder {
            Some(f) => format!("{f}/{name}"),
            None => name.clone(),
        };
        if self.docs.iter().any(|o| o.id != id && o.path == path) {
            return Err("name already taken".to_string());
        }
        let target = match folder {
            Some(f) => format!("{f}/"),
            None => "/".to_string(),
        };
        if let Some(d) = self.doc_mut(id) {
            if d.path != path {
                let from = d.path.clone();
                d.path = path;
                self.stack.push(Change::Moved {
                    id,
                    from,
                    label: format!("{name} → {target}"),
                });
            }
        }
        Ok(())
    }

    /// Drop a dragged file onto navigator row `row_idx` (the release
    /// target): a folder row moves the file INTO that folder, a file row
    /// moves it NEXT TO that file, past the list end means root. The
    /// pane's drag only measures rows; the semantics live here.
    /// Test seam: resolve + move in one step (the live UI resolves the
    /// target synchronously and defers only the mutation — slint#6426).
    #[cfg(test)]
    pub fn drop_on_row(&mut self, id: DocId, row_idx: usize) -> Result<(), String> {
        let folder = self.drop_target(row_idx);
        self.move_to(id, folder.as_deref())
    }

    /// The folder a drop on navigator row `row_idx` addresses (`None` =
    /// root). Public so the UI can resolve the target SYNCHRONOUSLY in the
    /// pointer callback — the mutation is deferred one tick (slint#6426),
    /// and a model re-sync in that gap must not re-point the index.
    pub fn drop_target(&self, row_idx: usize) -> Option<String> {
        let rows = self.nav_rows();
        match rows.get(row_idx) {
            Some(r) if r.kind == RowKind::Folder => Some(r.path.clone()),
            Some(r) => self.doc(r.id).and_then(|d| d.folder().map(String::from)),
            None => None,
        }
    }

    /// Drop a dragged FOLDER onto navigator row `row_idx`: it moves UNDER
    /// the target folder with its whole subtree (a file row targets its
    /// folder, past the end means root). Onto itself or a descendant
    /// refuses — that would be a cycle.
    /// Test seam — see [`Wiki::drop_on_row`].
    #[cfg(test)]
    pub fn drop_folder_on_row(&mut self, name: &str, row_idx: usize) -> Result<(), String> {
        let folder = self.drop_target(row_idx);
        self.move_folder_under(name, folder.as_deref())
    }

    /// The folder menu's explicit way out of its parent (the drag cannot
    /// target root when the list fills the pane).
    pub fn move_folder_to_root(&mut self, name: &str) -> Result<(), String> {
        self.move_folder_under(name, None)
    }

    /// Public twin of the drop: the UI calls it with a PRE-RESOLVED target.
    pub fn move_folder_under(&mut self, name: &str, target: Option<&str>) -> Result<(), String> {
        if !self.folders.iter().any(|f| f.name == name) {
            return Err("unknown folder".to_string());
        }
        let seg = name.rsplit('/').next().unwrap_or(name).to_string();
        let new = match target {
            Some(t) => {
                if t == name || t.starts_with(&format!("{name}/")) {
                    // itself / a descendant: a cycle — except the no-op
                    // "dropped where it already sits"
                    if t == name {
                        return Ok(());
                    }
                    return Err("into itself".to_string());
                }
                if !self.folders.iter().any(|f| f.name == t) {
                    return Err("unknown folder".to_string());
                }
                format!("{t}/{seg}")
            }
            None => seg,
        };
        if new == name {
            return Ok(()); // already there (its own parent level)
        }
        self.rewrite_folder_path(name, &new)?;
        self.stack.push(Change::RenamedFolder {
            from: name.to_string(),
            label: format!("{name}/ → {new}/"),
            to: new,
        });
        Ok(())
    }

    /// Delete (toolbar 🗑️ / Del / menu): a base-backed doc becomes a RED
    /// pending deletion (visible, struck, tab closed); a locally added doc
    /// vanishes entirely — there is nothing to vote on.
    pub fn delete(&mut self, id: DocId) {
        let Some(d) = self.doc(id) else { return };
        if d.deleted {
            return; // already a pending deletion
        }
        let is_added = d.base.is_none();
        let label = d.name().to_string();
        let snapshot = d.clone();
        self.close_tab(id);
        if is_added {
            self.docs.retain(|d| d.id != id);
            if self.marked == Some(id) {
                self.marked = None;
            }
            self.stack.push(Change::DeletedAdded { doc: snapshot, label });
        } else {
            if let Some(d) = self.doc_mut(id) {
                d.deleted = true;
            }
            self.stack.push(Change::DeletedDoc { id, label });
        }
        if self.renaming == Some(id) {
            self.renaming = None;
        }
    }

    /// Delete a folder and its subtree: every file under it is deleted
    /// (base-backed ones stay as struck pending deletions — their folder
    /// rows stay with them); folder entries cease only where nothing
    /// references them any more.
    pub fn delete_folder(&mut self, name: &str) {
        let prefix = format!("{name}/");
        let ids: Vec<DocId> = self
            .docs
            .iter()
            .filter(|d| d.path.starts_with(&prefix) && !d.deleted)
            .map(|d| d.id)
            .collect();
        for id in ids {
            self.delete(id);
        }
        // pushed deepest-FIRST (parent last), so LIFO undo re-adds the
        // parent before its children — the other order restores an
        // invisible orphan on a single undo (review 2026-08-15)
        let mut removable: Vec<(String, bool)> = self
            .folders
            .iter()
            .filter(|f| f.name == name || f.name.starts_with(&prefix))
            .filter(|f| {
                let sub = format!("{}/", f.name);
                !self.docs.iter().any(|d| d.path.starts_with(&sub))
            })
            .map(|f| (f.name.clone(), f.added))
            .collect();
        removable.sort_by_key(|(n, _)| std::cmp::Reverse(n.split('/').count()));
        for (n, was_added) in removable {
            self.folders.retain(|f| f.name != n);
            if self.renaming_folder.as_deref() == Some(n.as_str()) {
                self.renaming_folder = None;
            }
            if self.marked_folder.as_deref() == Some(n.as_str()) {
                self.marked_folder = None;
            }
            self.stack.push(Change::DeletedFolder {
                label: format!("{n}/"),
                name: n,
                was_added,
            });
        }
    }

    // ---- editing + diff ---------------------------------------------------

    /// The raw editor's buffer flows here on every edit; reverting to the
    /// base bytes turns the doc Unchanged again. One RUN of keystrokes on a
    /// doc coalesces into a single stack entry (its `before` is the state
    /// the run started from); switching docs starts a new run.
    pub fn set_raw(&mut self, id: DocId, raw: &str) {
        self.write_raw(id, raw, true);
    }

    /// A DISCRETE write (the tag and semantic-link modals): its own stack
    /// entry, so one Undo takes back the modal's change and not the run of
    /// keystrokes that happened to come before it.
    fn set_raw_discrete(&mut self, id: DocId, raw: &str) {
        self.write_raw(id, raw, false);
    }

    fn write_raw(&mut self, id: DocId, raw: &str, coalescing: bool) {
        let Some(d) = self.doc(id) else { return };
        if d.deleted || d.raw == raw {
            return;
        }
        let coalesce = coalescing
            && matches!(self.stack.last(), Some(Change::Edited { id: last, .. }) if *last == id);
        if !coalesce {
            self.stack.push(Change::Edited {
                id,
                before: d.raw.clone(),
                label: d.name().to_string(),
            });
        }
        if let Some(d) = self.doc_mut(id) {
            d.raw = raw.to_string();
        }
    }

    /// The active doc's preview: working blocks with their diff verdicts,
    /// plus struck ghosts for base blocks the working copy dropped.
    pub fn preview(&self, id: DocId) -> Vec<(Block, BlockStatus)> {
        #[cfg(test)]
        counters::bump_preview();
        let Some(d) = self.doc(id) else {
            return Vec::new();
        };
        let blocks = |raw: &str| if d.is_schema() { schema_blocks(raw) } else { parse_blocks(body_of(raw)) };
        let work = blocks(&d.raw);
        let Some(base_raw) = d.base.as_ref().and_then(|b| b.raw.as_deref()) else {
            // no base at all is a local addition; a base whose bytes are
            // not fetched yet has nothing to diff against, and painting
            // the document green would claim it is new
            let st = if d.base.is_none() {
                BlockStatus::Added
            } else {
                BlockStatus::Same
            };
            return work.into_iter().map(|b| (b, st)).collect();
        };
        let old = blocks(base_raw);
        let mut out = Vec::new();
        // past the deadline the diff is coarser, never wrong
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
        for op in capture_diff_slices_deadline(Algorithm::Myers, &old, &work, Some(deadline)) {
            match op {
                DiffOp::Equal { new_index, len, .. } => {
                    for b in &work[new_index..new_index + len] {
                        out.push((b.clone(), BlockStatus::Same));
                    }
                }
                DiffOp::Insert {
                    new_index, new_len, ..
                } => {
                    for b in &work[new_index..new_index + new_len] {
                        out.push((b.clone(), BlockStatus::Added));
                    }
                }
                DiffOp::Delete {
                    old_index, old_len, ..
                } => {
                    for b in &old[old_index..old_index + old_len] {
                        out.push((b.clone(), BlockStatus::Removed));
                    }
                }
                DiffOp::Replace {
                    old_index,
                    old_len,
                    new_index,
                    new_len,
                } => {
                    // pair old/new positionally: pairs render as Changed,
                    // excess old blocks stay visible as Removed ghosts,
                    // excess new ones are Added — a lopsided replace must
                    // not swallow a deletion
                    for i in 0..new_len.max(old_len) {
                        if i < new_len && i < old_len {
                            out.push((work[new_index + i].clone(), BlockStatus::Changed));
                        } else if i < new_len {
                            out.push((work[new_index + i].clone(), BlockStatus::Added));
                        } else {
                            out.push((old[old_index + i].clone(), BlockStatus::Removed));
                        }
                    }
                }
            }
        }
        out
    }

    /// The active doc's front matter as INFOBOX rows (§4.10): the viewer
    /// shows the header as a property table, the editor keeps the raw
    /// text. A header outside the subset yields no rows - the same
    /// verdict the index reaches, from the same parser.
    pub fn infobox(&self, id: DocId) -> Vec<InfoRow> {
        let Some(d) = self.doc(id).filter(|d| !d.is_schema()) else {
            return Vec::new();
        };
        let work = info_props(&d.raw);
        // unfetched: compare against ITSELF so nothing colours
        let base = d.base.as_ref().map(|b| match &b.raw {
            Some(raw) => info_props(raw),
            None => work.clone(),
        });
        let mut keys: Vec<String> = work.keys().cloned().collect();
        if let Some(b) = &base {
            keys.extend(b.keys().filter(|k| !work.contains_key(*k)).cloned());
        }
        keys.sort_unstable();
        let empty: Vec<(String, String)> = Vec::new();
        let mut out = Vec::new();
        for key in keys {
            let w = work.get(&key).unwrap_or(&empty);
            let b = base.as_ref().and_then(|m| m.get(&key)).unwrap_or(&empty);
            for i in 0..w.len().max(b.len()) {
                // paired positionally, like the prose diff pairs a replace
                let (value, status) = match (w.get(i), b.get(i)) {
                    (Some(wv), Some(bv)) if wv == bv => (wv, 0u8),
                    (Some(wv), Some(_)) => (wv, 2),
                    (Some(wv), None) => (wv, 1),
                    (None, Some(bv)) => (bv, 3),
                    (None, None) => continue,
                };
                out.push(InfoRow {
                    // every row names its key: it renders as a chip of its
                    // own, and a chip without its predicate says nothing
                    key: key.clone(),
                    value: value.0.clone(),
                    link: value.1.clone(),
                    status,
                    hue: if key == TAG_KEY {
                        i16::try_from(tag_hue(&value.0)).unwrap_or(0)
                    } else {
                        -1
                    },
                });
            }
        }
        out
    }

    /// The active doc's cross-links: `.md` link targets in order of first
    /// appearance.
    pub fn links(&self, id: DocId) -> Vec<String> {
        // the BODY's links: a header relation is an infobox row, not a
        // second entry here — the graph splits the same way
        self.doc(id)
            .filter(|d| !d.is_schema())
            .map(|d| parse_links(body_of(&d.raw)))
            .unwrap_or_default()
    }

    // ---- the changeset stack ----------------------------------------------

    /// Recorded actions on the stack (test seam; the panel's visibility
    /// reads the synced `cs-rows` model length).
    #[cfg(test)]
    pub fn stack_len(&self) -> usize {
        self.stack.len()
    }

    /// The panel's action list, oldest first.
    pub fn stack_rows(&self) -> Vec<StackRow> {
        self.stack
            .iter()
            .map(|c| {
                let (kind, label) = match c {
                    Change::CreatedFolder { name } => (ChangeKind::CreatedFolder, format!("{name}/")),
                    Change::Created { label, .. } => (ChangeKind::Created, label.clone()),
                    Change::Renamed { label, .. } | Change::RenamedFolder { label, .. } => {
                        (ChangeKind::Renamed, label.clone())
                    }
                    Change::Moved { label, .. } | Change::MovedFolder { label, .. } => {
                        (ChangeKind::Moved, label.clone())
                    }
                    Change::DeletedDoc { label, .. }
                    | Change::DeletedAdded { label, .. }
                    | Change::DeletedFolder { label, .. } => (ChangeKind::Deleted, label.clone()),
                    Change::Edited { label, .. } => (ChangeKind::Edited, label.clone()),
                };
                StackRow { kind, label }
            })
            .collect()
    }

    /// Undo the latest action (LIFO). Refuses when the inverse would
    /// collide with the current tree — possible only after a per-file
    /// revert re-occupied a path mid-stack; the entry then stays put.
    pub fn undo(&mut self) -> Result<(), String> {
        let Some(change) = self.stack.last().cloned() else {
            return Err("nothing to undo".to_string());
        };
        match change {
            Change::Created { id, .. } => {
                self.close_tab(id);
                self.docs.retain(|d| d.id != id);
                if self.marked == Some(id) {
                    self.marked = None;
                }
                if self.renaming == Some(id) {
                    self.renaming = None;
                }
            }
            Change::CreatedFolder { ref name } => {
                let prefix = format!("{name}/");
                if self.docs.iter().any(|d| d.path.starts_with(&prefix))
                    || self.folders.iter().any(|f| f.name.starts_with(&prefix))
                {
                    return Err("folder not empty".to_string());
                }
                self.folders.retain(|f| !(f.added && f.name == *name));
            }
            Change::Renamed { id, ref from, .. } | Change::Moved { id, ref from, .. } => {
                if self.docs.iter().any(|o| o.id != id && o.path == *from) {
                    return Err("name already taken".to_string());
                }
                if let Some(d) = self.doc_mut(id) {
                    d.path = from.clone();
                }
            }
            Change::DeletedDoc { id, .. } => {
                if let Some(d) = self.doc_mut(id) {
                    d.deleted = false;
                }
            }
            Change::DeletedAdded { ref doc, .. } => {
                if self.docs.iter().any(|o| o.path == doc.path) {
                    return Err("name already taken".to_string());
                }
                self.docs.push(doc.clone());
            }
            Change::Edited { id, ref before, .. } => {
                if let Some(d) = self.doc_mut(id) {
                    d.raw = before.clone();
                }
            }
            Change::RenamedFolder { ref from, ref to, .. } => {
                self.rewrite_folder_path(to, from)?;
            }
            Change::MovedFolder { ref from, ref ids, was_added, .. } => {
                for id in ids {
                    if let Some(d) = self.doc(*id) {
                        let back = format!("{from}/{}", d.name());
                        if self.docs.iter().any(|o| o.id != *id && o.path == back) {
                            return Err("name already taken".to_string());
                        }
                    }
                }
                if !self.folders.iter().any(|f| f.name == *from) {
                    self.folders.push(Folder {
                        name: from.clone(),
                        open: true,
                        added: was_added,
                    });
                }
                for id in ids {
                    let name = self.doc(*id).map(|d| d.name().to_string());
                    if let (Some(name), Some(d)) = (name, self.doc_mut(*id)) {
                        d.path = format!("{from}/{name}");
                    }
                }
            }
            Change::DeletedFolder { ref name, was_added, .. } => {
                if !self.folders.iter().any(|f| f.name == *name) {
                    self.folders.push(Folder {
                        name: name.clone(),
                        open: true,
                        added: was_added,
                    });
                }
            }
        }
        self.stack.pop();
        Ok(())
    }

    /// Drop the whole changeset: every doc back to base, added docs and
    /// folders gone, stack cleared.
    pub fn revert_all(&mut self) {
        let added: Vec<DocId> = self
            .docs
            .iter()
            .filter(|d| d.base.is_none())
            .map(|d| d.id)
            .collect();
        for id in added {
            self.close_tab(id);
            if self.marked == Some(id) {
                self.marked = None;
            }
            if self.renaming == Some(id) {
                self.renaming = None;
            }
        }
        self.docs.retain(|d| d.base.is_some());
        for d in &mut self.docs {
            if let Some(b) = &d.base {
                d.path = b.path.clone();
                if let Some(raw) = &b.raw {
                    d.raw = raw.clone();
                }
            }
            d.deleted = false;
        }
        // folders follow the reverted docs: a renamed or merged base folder
        // returns under its base name, empty added ones go
        self.renaming_folder = None;
        self.marked_folder = None;
        let mut seen = std::collections::HashSet::new();
        let referenced: Vec<String> =
            self.docs.iter().filter_map(|d| d.folder()).filter(|f| seen.insert(*f)).map(String::from).collect();
        self.folders.retain(|f| {
            let prefix = format!("{}/", f.name);
            referenced.iter().any(|r| *r == f.name || r.starts_with(&prefix))
        });
        for r in referenced {
            self.ensure_folder_chain(&r, false);
        }
        self.stack.clear();
    }

    /// Revert ONE base-backed doc to its base state (content, path,
    /// deletion) and drop its stack entries; the rest of the stack stays.
    pub fn revert_doc(&mut self, id: DocId) -> Result<(), String> {
        let Some(d) = self.doc(id) else {
            return Err("unknown file".to_string());
        };
        let Some(base) = d.base.clone() else {
            return Err("a draft has no base".to_string());
        };
        if self.docs.iter().any(|o| o.id != id && o.path == base.path) {
            return Err("name already taken".to_string());
        }
        if let Some(d) = self.doc_mut(id) {
            d.path = base.path;
            let Some(raw) = base.raw else {
                return Err("this document's ratified text is not loaded yet".to_string());
            };
            d.raw = raw;
            d.deleted = false;
        }
        self.stack.retain(|c| {
            !matches!(c,
                Change::Renamed { id: cid, .. }
                | Change::Moved { id: cid, .. }
                | Change::DeletedDoc { id: cid, .. }
                | Change::Edited { id: cid, .. } if *cid == id)
        });
        Ok(())
    }

    /// Folder names in display order (test seam).
    #[cfg(test)]
    pub fn folders_named(&self) -> Vec<String> {
        self.folders.iter().map(|f| f.name.clone()).collect()
    }

    /// The NET change summary the panel shows.
    pub fn changeset_counts(&self) -> ChangesetCounts {
        let mut c = ChangesetCounts::default();
        for d in &self.docs {
            match (&d.base, d.deleted) {
                (None, _) => c.added += 1,
                (Some(_), true) => c.deleted += 1,
                (Some(b), false) => {
                    if b.path != d.path {
                        c.moved += 1;
                    }
                    if b.raw.as_deref() != Some(d.raw.as_str()) {
                        let before = b.raw.as_deref().unwrap_or_default();
                        c.lines += molt_core::wiki_patch::touched_lines(before, &d.raw);
                    }
                }
            }
        }
        c
    }

    /// Whether the OPEN document can be tagged: its ratified bytes have
    /// to be here (the lazy base) and it must not carry a header already.
    pub fn can_add_tags(&self) -> bool {
        self.active().is_some_and(header_addable)
    }

    /// Give the open document a header holding exactly these tags. Blank
    /// and repeated entries drop out; nothing is written when none
    /// survive. The pane stays in the VIEWER - the member asked for tags,
    /// not for a YAML lesson.
    pub fn set_tags(&mut self, id: DocId, tags: &[String]) -> bool {
        let Some(d) = self.doc(id) else {
            return false;
        };
        if !header_addable(d) {
            return false;
        }
        let mut kept: Vec<String> = Vec::new();
        for t in tags {
            let t = clean_tag(t);
            if !t.is_empty() && !kept.contains(&t) {
                kept.push(t);
            }
        }
        if kept.is_empty() {
            return false;
        }
        let literals: Vec<String> = kept.iter().map(|t| tag_literal(t)).collect();
        let next = format!("---\n{}: [{}]\n---\n{}", TAG_KEY, literals.join(", "), d.raw);
        // the engine is the arbiter: a header it cannot read back is not
        // one this program writes
        let holds = molt_engine::properties(&next)
            .0
            .and_then(|m| m.get(TAG_KEY).map(|v| molt_engine::header_value_list(Some(v))))
            .is_some_and(|got| {
                got == kept
                    .iter()
                    .map(|t| serde_json::Value::String(t.clone()))
                    .collect::<Vec<_>>()
            });
        if !holds {
            return false;
        }
        self.set_raw_discrete(id, &next);
        true
    }

    // ---- the + Tag modal ---------------------------------------------------

    /// The modal's rows. One empty row is the opened state.
    pub fn tag_rows(&self) -> &[String] {
        &self.ont.tags
    }

    /// Open the modal on one empty row.
    pub fn tag_open(&mut self) {
        self.ont.tags = vec![String::new()];
    }

    pub fn tag_add(&mut self, value: &str) {
        self.ont.tags.push(value.to_string());
    }

    pub fn tag_set(&mut self, i: usize, value: &str) {
        if let Some(row) = self.ont.tags.get_mut(i) {
            *row = value.to_string();
        }
    }

    pub fn tag_remove(&mut self, i: usize) {
        if i < self.ont.tags.len() {
            self.ont.tags.remove(i);
        }
    }

    /// At least one row would survive the write - an all-blank draft must
    /// not arm a button that then does nothing.
    pub fn tag_ready(&self) -> bool {
        self.ont.tags.iter().any(|t| !clean_tag(t).is_empty())
    }

    /// Write the drafted tags into the open document's header.
    pub fn tag_commit(&mut self) -> bool {
        let Some(id) = self.active_id() else {
            return false;
        };
        let tags = std::mem::take(&mut self.ont.tags);
        self.set_tags(id, &tags)
    }

    // ---- the semantic-link modal --------------------------------------------

    /// Open the modal on the document `target` (empty = nothing picked).
    pub fn link_open(&mut self, target: &str) {
        self.ont = OntologyDraft {
            target: target.to_string(),
            name: self.title_of(target),
            open: true,
            ..OntologyDraft::default()
        };
    }

    /// The modal closed without writing anything.
    pub fn link_close(&mut self) {
        self.ont = OntologyDraft::default();
    }

    pub fn link_name(&self) -> &str {
        &self.ont.name
    }

    pub fn link_target(&self) -> &str {
        &self.ont.target
    }

    pub fn link_filter(&self) -> &str {
        &self.ont.filter
    }

    pub fn link_custom(&self) -> &str {
        &self.ont.custom
    }

    pub fn link_header(&self) -> bool {
        self.ont.header
    }

    pub fn link_qualifiers(&self) -> &str {
        &self.ont.quals
    }

    /// Why the last commit wrote nothing (a `LINK_ERR_*` code).
    pub fn link_error(&self) -> &str {
        self.ont.error
    }

    /// Switch the write between the prose and the front matter. A header
    /// this program cannot read back is not one it offers to write.
    pub fn set_link_header(&mut self, on: bool) {
        if on && !self.can_write_header() {
            return;
        }
        self.ont.header = on;
        self.ont.error = "";
    }

    pub fn set_link_qualifiers(&mut self, line: &str) {
        self.ont.quals = line.to_string();
        self.ont.error = "";
    }

    /// The raw editor's caret, in bytes into the OPEN document's raw text.
    pub fn set_cursor(&mut self, at: usize) {
        self.cursor = self.active_id().map(|id| (id, at));
    }

    pub fn set_link_name(&mut self, name: &str) {
        self.ont.name = name.to_string();
    }

    pub fn set_link_filter(&mut self, needle: &str) {
        self.ont.filter = needle.to_string();
    }

    pub fn set_link_custom(&mut self, key: &str) {
        self.ont.custom = key.to_string();
    }

    /// Pick a target; the name follows it unless the member typed one.
    pub fn set_link_target(&mut self, path: &str) {
        let followed = self.ont.name.is_empty() || self.ont.name == self.title_of(&self.ont.target);
        self.ont.error = "";
        self.ont.target = path.to_string();
        if followed {
            self.ont.name = self.title_of(path);
        }
    }

    /// The documents this link can point at: every base path but the open
    /// one, narrowed by the filter needle.
    pub fn link_targets(&self) -> Vec<String> {
        if !self.ont.open {
            return Vec::new();
        }
        let open = self.active().map(|d| d.path.clone()).unwrap_or_default();
        let needle = self.ont.filter.to_lowercase();
        self.docs
            .iter()
            .filter(|d| !d.deleted && d.path != open)
            .filter(|d| needle.is_empty() || d.path.to_lowercase().contains(&needle))
            .take(MAX_LINK_TARGETS)
            .map(|d| d.path.clone())
            .collect()
    }

    /// What this republic already uses as a relation, from the engine's
    /// header inventory (`Command::WikiProps`).
    pub fn set_relation_vocab(&mut self, keys: Vec<String>) {
        self.relation_vocab = keys;
    }

    /// The relations on offer: what the republic already says FIRST, then
    /// the built-in vocabulary, then anything the member added by hand -
    /// each with whether it is switched on. A relation stays on the list
    /// when it is switched off again.
    pub fn link_relations(&self) -> Vec<(String, bool)> {
        let mut keys: Vec<String> = Vec::new();
        let offered = self
            .relation_vocab
            .iter()
            .map(String::as_str)
            .chain(RELATIONS)
            .chain(self.ont.extra.iter().chain(&self.ont.on).map(String::as_str));
        for k in offered {
            if !keys.iter().any(|have| have == k) {
                keys.push(k.to_string());
            }
        }
        keys.into_iter()
            .map(|k| {
                let on = self.ont.on.contains(&k);
                (k, on)
            })
            .collect()
    }

    pub fn link_toggle(&mut self, key: &str) {
        // every edit to the draft drops the last refusal: it described a
        // write the member is already changing
        self.ont.error = "";
        if let Some(i) = self.ont.on.iter().position(|k| k == key) {
            self.ont.on.remove(i);
        } else if molt_engine::header_key_ok(key) {
            self.ont.on.push(key.to_string());
        }
    }

    /// Add the typed relation to the offer, switched on. The subset's own
    /// key rule decides - a key it would reject never reaches a header.
    pub fn link_add_custom(&mut self) -> bool {
        let key = self.ont.custom.trim().to_string();
        if !molt_engine::header_key_ok(&key) {
            return false;
        }
        self.ont.custom.clear();
        if !self.ont.extra.contains(&key) {
            self.ont.extra.push(key.clone());
        }
        if !self.ont.on.contains(&key) {
            self.ont.on.push(key);
        }
        true
    }

    /// A link is ready when it has a target, at least one relation, and a
    /// document the CHOSEN form can be written into.
    pub fn link_ready(&self) -> bool {
        !self.ont.target.is_empty()
            && !self.ont.on.is_empty()
            && if self.ont.header {
                self.can_write_header()
            } else {
                self.can_write_body()
            }
    }

    /// Write the drafted link where the member chose. On a refusal the
    /// draft STAYS, carrying the reason: the modal is still up and the
    /// member has something to correct.
    pub fn link_commit(&mut self) -> bool {
        self.ont.error = "";
        if !self.link_ready() {
            return false;
        }
        let Some(id) = self.active_id() else {
            return false;
        };
        let draft = self.ont.clone();
        let done = if draft.header {
            match parse_qualifiers(&draft.quals) {
                None => Err(LINK_ERR_QUAL_SYNTAX),
                // no qualifiers, no mapping: this is the plain header key
                Some(quals) if quals.is_empty() => self
                    .add_relations(id, &draft.on, &draft.target, &draft.name)
                    .then_some(())
                    .ok_or(LINK_ERR_HEADER),
                Some(quals) => {
                    self.add_qualified(id, &draft.on, &draft.target, &draft.name, &quals)
                }
            }
        } else {
            self.add_inline_relations(id, &draft.on, &draft.target, &draft.name)
        };
        match done {
            Ok(()) => {
                self.ont = OntologyDraft::default();
                true
            }
            Err(code) => {
                self.ont.error = code;
                false
            }
        }
    }

    /// Whether the open document's header can be written at all: its
    /// ratified bytes have to be here (the lazy base), and a header it
    /// already carries has to be one the engine reads - this program does
    /// not edit inside a block the parser rejects.
    pub fn can_write_header(&self) -> bool {
        self.active().is_some_and(|d| {
            d.loaded()
                && !d.deleted
                && !d.is_schema()
                && match molt_engine::split_front_matter(&d.raw).0 {
                    None => true,
                    Some(_) => molt_engine::properties(&d.raw).0.is_some(),
                }
        })
    }

    /// Whether the open document's PROSE can be written: its ratified
    /// bytes have to be here, and that is all. An inline claim is a
    /// sentence, so a header the parser rejects does not block it.
    pub fn can_write_body(&self) -> bool {
        self.active().is_some_and(|d| d.loaded() && !d.deleted && !d.is_schema())
    }

    /// Add one link under each relation key. A key that is already there
    /// grows into a list; a document without a header gets one. The header
    /// is edited LINE-WISE - re-emitting it canonically would rewrite a
    /// member's own header on every link.
    pub fn add_relations(
        &mut self,
        id: DocId,
        keys: &[String],
        target: &str,
        name: &str,
    ) -> bool {
        let Some(d) = self.doc(id) else {
            return false;
        };
        if !d.loaded() || target.is_empty() {
            return false;
        }
        let keys: Vec<&String> = keys
            .iter()
            .filter(|k| molt_engine::header_key_ok(k))
            .collect();
        if keys.is_empty() {
            return false;
        }
        let display = link_display(None, target, name);
        let mut raw = d.raw.clone();
        for key in keys {
            let Some(next) = with_relation(&raw, key, &display) else {
                // a header the engine cannot read back stays untouched -
                // the button that got here is gated on the same question
                return false;
            };
            raw = next;
        }
        self.set_raw_discrete(id, &raw);
        true
    }

    /// Write one inline claim per relation into the document's PROSE,
    /// which is where the decision puts a relation
    /// (`wiki_semantic_gaps.md` §6): all of them in ONE insertion, so one
    /// Undo takes the whole claim back.
    ///
    /// WHERE it lands: the raw editor's caret while the editor is open on
    /// THIS document, else a new paragraph at the end of the body. Mid-line
    /// the insertion keeps exactly one space on each side where the
    /// neighbour is not whitespace. A caret that is stale, off a char
    /// boundary or inside the front matter falls back to the end rule
    /// rather than panicking - and so does a landing spot where the index
    /// would not see the link at all (a code block masks it). A write that
    /// still asserts nothing is refused.
    pub fn add_inline_relations(
        &mut self,
        id: DocId,
        keys: &[String],
        target: &str,
        name: &str,
    ) -> Result<(), &'static str> {
        let Some(d) = self.doc(id) else {
            return Err(LINK_ERR_BODY);
        };
        if !d.loaded() || d.deleted || target.is_empty() {
            return Err(LINK_ERR_BODY);
        }
        let keys: Vec<&String> = keys
            .iter()
            .filter(|k| molt_engine::header_key_ok(k))
            .collect();
        if keys.is_empty() {
            return Err(LINK_ERR_BODY);
        }
        let markup = keys
            .iter()
            .map(|k| link_display(Some(k), target, name))
            .collect::<Vec<_>>()
            .join(" ");
        // the edges the write must produce, read back with the INDEX's own
        // parser - a claim the graph cannot see is not a claim
        let want: Vec<molt_engine::BodyLink> = keys
            .iter()
            .map(|k| molt_engine::BodyLink {
                target: link_half(target),
                predicate: Some((*k).clone()),
            })
            .collect();
        let asserts = |doc: &str| {
            let got = molt_engine::body_links(body_of(doc));
            want.iter().all(|w| got.contains(w))
        };
        let raw = d.raw.clone();
        let at_caret = self
            .cursor
            .filter(|(c, _)| *c == id && self.editing)
            .and_then(|(_, at)| splice_at(&raw, at, &markup));
        let next = at_caret
            .filter(|s| asserts(s))
            .or_else(|| Some(appended(&raw, &markup)).filter(|s| asserts(s)))
            .ok_or(LINK_ERR_BODY)?;
        self.set_raw_discrete(id, &next);
        Ok(())
    }

    // ---- the + Datei picker (`wiki_files_and_images.md` §3.6) -------------

    /// The picker opened: re-read the republic's persistent files. A
    /// stale list would hide a file the members persisted a minute ago.
    pub fn file_open(&mut self) {
        self.files = FilePicker { open: true, ..FilePicker::default() };
    }

    /// The picker closed without inserting anything.
    pub fn file_close(&mut self) {
        self.files = FilePicker::default();
    }

    pub fn set_file_filter(&mut self, needle: &str) {
        self.files.filter = needle.to_string();
        self.files.error = "";
    }

    pub fn file_filter(&self) -> &str {
        &self.files.filter
    }

    pub fn file_error(&self) -> &str {
        self.files.error
    }

    /// The rows arrived. Before this an empty list means "still reading"
    /// ([`Wiki::file_loaded`]), which is a different sentence.
    pub fn set_file_rows(&mut self, rows: Vec<FilePick>) {
        self.files.asked.set(false);
        self.files.rows = rows;
        self.files.loaded = true;
    }

    pub fn file_loaded(&self) -> bool {
        self.files.loaded
    }

    /// The rows on offer, narrowed by the needle over name AND sharer.
    /// Filtering lives here, never in the .slint - the pane is a view.
    pub fn file_rows(&self) -> Vec<&FilePick> {
        if !self.files.open {
            return Vec::new();
        }
        let needle = self.files.filter.to_lowercase();
        self.files
            .rows
            .iter()
            .filter(|r| {
                needle.is_empty()
                    || r.name.to_lowercase().contains(&needle)
                    || r.member.to_lowercase().contains(&needle)
            })
            .take(MAX_LINK_TARGETS)
            .collect()
    }

    /// The picker wants the republic's files. CLAIMED like
    /// [`Wiki::wants_content`]: the face sync runs after every callback,
    /// and an unclaimed answer would mean a `ReadUploads` per keystroke.
    pub fn wants_files(&self) -> bool {
        if !self.files.open || self.files.loaded || self.files.asked.get() {
            return false;
        }
        self.files.asked.set(true);
        true
    }

    /// One click on a row: its reference lands in the open document and
    /// the picker closes. A refusal keeps it up, carrying the reason.
    pub fn file_pick(&mut self, checksum: &str) -> bool {
        self.files.error = "";
        let Some(id) = self.active_id() else {
            return false;
        };
        let Some(row) = self.files.rows.iter().find(|r| r.checksum == checksum) else {
            return false;
        };
        let Some(markup) = file_ref_markup(&row.name, &row.kind, &row.checksum) else {
            return false;
        };
        let Some(hex) = file_ref_hex(&row.checksum) else {
            return false;
        };
        match self.insert_file_ref(id, &markup, &hex) {
            Ok(()) => {
                self.files = FilePicker::default();
                true
            }
            Err(code) => {
                self.files.error = code;
                false
            }
        }
    }

    /// The semantic link's insertion path, over a file reference: the raw
    /// editor's caret while it is open on THIS document, else a new
    /// paragraph at the end - and the write is kept only where the
    /// GRAMMAR reads the reference back (a code fence swallows it).
    fn insert_file_ref(
        &mut self,
        id: DocId,
        markup: &str,
        hex: &str,
    ) -> Result<(), &'static str> {
        let Some(d) = self.doc(id) else {
            return Err(LINK_ERR_BODY);
        };
        if !d.loaded() || d.deleted {
            return Err(LINK_ERR_BODY);
        }
        let raw = d.raw.clone();
        let before = refs_to(&raw, hex);
        let landed = |doc: &str| refs_to(doc, hex) > before;
        let at_caret = self
            .cursor
            .filter(|(c, _)| *c == id && self.editing)
            .and_then(|(_, at)| splice_at(&raw, at, markup));
        let next = at_caret
            .filter(|s| landed(s))
            .or_else(|| Some(appended(&raw, markup)).filter(|s| landed(s)))
            .ok_or(LINK_ERR_BODY)?;
        self.set_raw_discrete(id, &next);
        Ok(())
    }

    /// Write the QUALIFIED relation - `key: { to, since, … }` - into the
    /// header, the one form the prose has no shape for. Same discipline as
    /// [`with_relation`]: the parser has to read back the old header plus
    /// exactly this value, or the document is left untouched.
    fn add_qualified(
        &mut self,
        id: DocId,
        keys: &[String],
        target: &str,
        name: &str,
        quals: &[(String, serde_json::Value)],
    ) -> Result<(), &'static str> {
        let Some(d) = self.doc(id) else {
            return Err(LINK_ERR_HEADER);
        };
        if !d.loaded() || d.deleted || target.is_empty() {
            return Err(LINK_ERR_HEADER);
        }
        let keys: Vec<&String> = keys
            .iter()
            .filter(|k| molt_engine::header_key_ok(k))
            .collect();
        if keys.is_empty() {
            return Err(LINK_ERR_HEADER);
        }
        let mut map = serde_json::Map::new();
        map.insert(
            "to".to_string(),
            serde_json::Value::String(link_display(None, target, name)),
        );
        for (k, v) in quals {
            // `to` carries the link itself; a second one would silently
            // replace what the member picked
            if map.insert(k.clone(), v.clone()).is_some() {
                return Err(LINK_ERR_QUAL_SYNTAX);
            }
        }
        let value = serde_json::Value::Object(map);
        let mut raw = d.raw.clone();
        for key in keys {
            let held = molt_engine::properties(&raw).0.and_then(|m| m.get(key).cloned());
            // a key already holding a plain value would grow into a list
            // mixing scalars and mappings - the subset READS that back, so
            // the member's own value would quietly become a sibling
            if held.is_some_and(|v| !qualified_shape(&v)) {
                return Err(LINK_ERR_QUALIFIED);
            }
            raw = with_qualified(&raw, key, &value).ok_or(LINK_ERR_HEADER)?;
        }
        self.set_raw_discrete(id, &raw);
        Ok(())
    }

    /// A document's title for the link's display half: its first heading,
    /// else its file name. Also the SUBJECT the preview's relation tooltip
    /// names - an inline claim is about the page, not about the sentence.
    pub fn title_of(&self, path: &str) -> String {
        if path.is_empty() {
            return String::new();
        }
        self.docs
            .iter()
            .find(|d| d.path == path)
            .and_then(|d| molt_engine::first_heading(&d.raw))
            .unwrap_or_else(|| {
                path.rsplit('/')
                    .next()
                    .unwrap_or(path)
                    .trim_end_matches(".md")
                    .to_string()
            })
    }

    /// One document's ratified bytes arrived (§4.10). An unedited doc
    /// follows them; an edited one keeps its working copy and now has
    /// something to diff against.
    pub fn load_base(&mut self, path: &str, content: &str) {
        // the attempt is over whatever the answer says about this path
        self.in_flight.get_mut().remove(path);
        let Some(d) = self
            .docs
            .iter_mut()
            .find(|d| d.base.as_ref().is_some_and(|b| b.path == path))
        else {
            return;
        };
        let unedited = d.status() == Status::Unchanged;
        if let Some(b) = d.base.as_mut() {
            b.raw = Some(content.to_string());
        }
        if unedited {
            d.raw = content.to_string();
        }
    }

    /// The document whose bytes are wanted next: the ACTIVE one first (it
    /// is what the human is looking at), then anything they changed
    /// without ever opening - a delete from the navigator, say, which
    /// needs the ratified text before it can become a patch. Always the
    /// BASE path: a locally renamed document's working path is one the
    /// ratified base does not carry, and `load_base` keys on the base
    /// path, so the answer could not land under anything else.
    ///
    /// The answer is CLAIMED: a path already in flight is skipped until
    /// its bytes land ([`Wiki::load_base`]) or the fetch gives up
    /// ([`Wiki::content_failed`]), so a sync per keystroke no longer means
    /// a `wiki_get` per keystroke (F5).
    pub fn wants_content(&self) -> Option<String> {
        let mut flight = self.in_flight.borrow_mut();
        let want = self
            .active()
            .and_then(|d| d.base.as_ref().filter(|_| !d.loaded()))
            .map(|b| b.path.clone())
            .filter(|p| !flight.contains(p))
            .or_else(|| {
                self.unloaded_changes()
                    .into_iter()
                    .find(|p| !flight.contains(p))
            })?;
        flight.insert(want.clone());
        Some(want)
    }

    /// The fetch gave up on this path (`content-failed`): it is askable
    /// again, so the next sync retries it.
    pub fn content_failed(&mut self, path: &str) {
        self.in_flight.get_mut().remove(path);
    }

    /// Distrust every fetch in progress and ask again - what the VOTE
    /// click does over bytes still in flight (§4.10): the member is
    /// waiting on them, and a request that was dropped somewhere would
    /// otherwise keep the queued vote waiting forever.
    pub fn requeue_content(&mut self) {
        self.in_flight.get_mut().clear();
    }

    /// A vote was fired over bytes that are still on their way: it is
    /// QUEUED, not refused (§4.10), and fires itself when they land.
    pub fn queue_vote(&mut self) {
        self.vote_pending = Some(self.stack.clone());
    }

    /// Is a queued vote still the changeset the member fired it over? Any
    /// later action makes it a different thing to sign, so it lapses.
    pub fn vote_pending(&self) -> bool {
        self.vote_pending
            .as_deref()
            .is_some_and(|s| s == self.stack.as_slice())
    }

    /// Drop a queued vote - it fired, or the member superseded it.
    pub fn clear_vote(&mut self) {
        self.vote_pending = None;
    }

    /// Changed documents whose ratified bytes are not fetched yet. A
    /// patch cannot be built over them, and the vote has to say so rather
    /// than look net-empty (§4.10).
    pub fn unloaded_changes(&self) -> Vec<String> {
        self.docs
            .iter()
            .filter(|d| d.status() != Status::Unchanged && !d.loaded())
            .filter_map(|d| d.base.as_ref().map(|b| b.path.clone()))
            .collect()
    }

    /// Locally added folders that hold no document. A git patch names
    /// FILES - git has no empty directory - so these are local
    /// scaffolding the republic cannot be asked to ratify. They are the
    /// reason a changeset can look non-empty and still have nothing to
    /// propose, and they must NEVER be reverted as if they were noise:
    /// the folder is the member's work, it is just not a change yet.
    pub fn empty_added_folders(&self) -> Vec<String> {
        self.folders
            .iter()
            .filter(|f| f.added)
            .filter(|f| {
                let prefix = format!("{}/", f.name);
                !self
                    .docs
                    .iter()
                    .any(|d| !d.deleted && d.path.starts_with(&prefix))
            })
            .map(|f| f.name.clone())
            .collect()
    }

    /// The net changeset as ONE git-format patch, built by the ONE emitter
    /// (`molt_core::wiki_patch`) the engine's structured writes use too.
    /// `None` when nothing net-changed.
    pub fn build_patch(&self) -> Option<String> {
        let (base, after, renames) = self.trees()?;
        molt_core::wiki_patch::build_patch(&base, &after, &renames)
    }

    /// The working set as the emitter reads it: the ratified tree, the tree
    /// a vote would seal, and which new path came from which old one - the
    /// `Doc` model's base path + deleted flag, projected. `None` when a
    /// changed document's ratified bytes are not here: a patch over bytes
    /// this node does not hold would be a LIE about what the members
    /// ratified (§4.10).
    fn trees(&self) -> Option<Trees> {
        if !self.unloaded_changes().is_empty() {
            return None;
        }
        let mut base = std::collections::BTreeMap::new();
        let mut after = std::collections::BTreeMap::new();
        let mut renames = std::collections::BTreeMap::new();
        // UNCHANGED documents contribute nothing - and that is not an
        // optimisation: a document whose ratified bytes were dropped under
        // an edit reads Unchanged (`Doc::status`), and diffing its working
        // copy against the empty base would propose deleting everything the
        // members ratified.
        for d in self.docs.iter().filter(|d| d.status() != Status::Unchanged) {
            if let Some(b) = &d.base {
                base.insert(b.path.clone(), b.raw.clone().unwrap_or_default());
            }
            if d.deleted {
                continue;
            }
            after.insert(d.path.clone(), d.raw.clone());
            if let Some(b) = &d.base {
                if b.path != d.path {
                    renames.insert(d.path.clone(), b.path.clone());
                }
            }
        }
        Some((base, after, renames))
    }

    /// Markdown link markup for a doc: `[name](path)` (copy-link).
    pub fn link_markup(&self, id: DocId) -> Option<String> {
        self.doc(id).map(|d| {
            let stem = d.name().trim_end_matches(".md").to_string();
            format!("[{stem}]({})", d.path)
        })
    }
}

// ---- markdown → blocks ----------------------------------------------------

/// Pseudo-render markdown into the pane's block primitives. H1 → 0, deeper
/// headings → 1, paragraphs → 2, list items → 3, code blocks → 4,
/// an `upload:` image → 5 (`wiki_files_and_images.md` §3.4), a pipe
/// table → 6 (`wiki_preview_tables.md`); inline markup flattens to its
/// text.
pub fn parse_blocks(raw: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut cur: Option<Block> = None;
    let mut in_item = false;
    // the `.md` or `upload:` target while inside a link — every other
    // destination stays a plain run
    let mut link = String::new();
    // the open `upload:` image: its destination and the alt collected so
    // far. A picture is a block of its own, so the text around it is cut
    // at the markup and resumes after it.
    let mut img: Option<(String, String)> = None;
    // the open table; a cell collects in `cur` like a paragraph would
    let mut table: Option<TableBuild> = None;
    let mut cells_left = MAX_TABLE_CELLS;
    for (ev, range) in Parser::new_ext(raw, Options::ENABLE_TABLES).into_offset_iter() {
        match ev {
            Event::Start(Tag::Table(aligns)) => {
                if let Some(b) = cur.take() {
                    finish_block(b, &mut out);
                }
                table = Some(TableBuild {
                    aligns,
                    rows: Vec::new(),
                    cells: Vec::new(),
                    count: 0,
                });
            }
            Event::Start(Tag::TableHead | Tag::TableRow) => {}
            Event::Start(Tag::TableCell) => {
                cur = Some(Block::new(2));
            }
            Event::End(TagEnd::TableCell) => {
                if let (Some(t), Some(mut b)) = (&mut table, cur.take()) {
                    // the parser pads short rows: a few bytes can be many cells
                    t.count += 1;
                    if t.count > cells_left {
                        t.rows = Vec::new();
                        t.cells = Vec::new();
                        continue;
                    }
                    expand_wiki_links(&mut b);
                    t.cells.push(Cell {
                        text: b.text,
                        spans: b.spans,
                        ..Cell::default()
                    });
                }
            }
            Event::End(TagEnd::TableHead | TagEnd::TableRow) => {
                if let Some(t) = table.as_mut().filter(|t| t.count <= cells_left) {
                    t.rows.push(Row {
                        head: matches!(ev, Event::End(TagEnd::TableHead)),
                        cells: std::mem::take(&mut t.cells),
                    });
                }
            }
            Event::End(TagEnd::Table) => {
                if let Some(t) = table.take() {
                    if t.count > cells_left {
                        let mut b = Block::new(4);
                        b.text = raw[range].to_string();
                        finish_block(b, &mut out);
                    } else {
                        cells_left -= t.count;
                        out.push(t.block());
                    }
                }
            }
            Event::Start(Tag::Heading { level, .. }) => {
                cur = Some(Block::new(u8::from(level != HeadingLevel::H1)));
            }
            Event::Start(Tag::Item) => {
                in_item = true;
                cur = Some(Block::new(3));
            }
            // a loose list item wraps its text in a paragraph — the bullet
            // block in progress keeps collecting, so no new block there
            Event::Start(Tag::Paragraph) if !in_item => {
                cur = Some(Block::new(2));
            }
            Event::Start(Tag::CodeBlock(_)) => {
                cur = Some(Block::new(4));
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                let dest = dest_url.to_string();
                if dest.ends_with(".md")
                    || molt_core::wiki_refs::checksum_of(&dest).is_some()
                {
                    link = dest;
                }
            }
            Event::End(TagEnd::Link) => {
                link.clear();
            }
            // inside a link the picture is part of the run: splitting
            // there would tear the enclosing sentence apart; in a cell
            // it reads as its alt text - a grid holds no picture block
            Event::Start(Tag::Image { dest_url, .. }) if link.is_empty() && table.is_none() => {
                let dest = dest_url.to_string();
                if molt_core::wiki_refs::checksum_of(&dest).is_some() {
                    img = Some((dest, String::new()));
                }
            }
            Event::End(TagEnd::Image) => {
                if let Some((dest, alt)) = img.take() {
                    let kind = cur.as_ref().map_or(2, |b| b.kind);
                    if let Some(b) = cur.take() {
                        finish_block(b, &mut out);
                    }
                    let alt = alt.trim().to_string();
                    out.push(Block {
                        kind: 5,
                        text: alt.clone(),
                        spans: vec![Span {
                            text: alt,
                            link: dest,
                            rel: String::new(),
                        }],
                        rows: Vec::new(),
                    });
                    cur = Some(Block::new(kind));
                }
            }
            Event::End(TagEnd::Heading(_) | TagEnd::CodeBlock | TagEnd::Item)
            | Event::End(TagEnd::Paragraph) => {
                if matches!(ev, Event::End(TagEnd::Item)) {
                    in_item = false;
                } else if in_item {
                    // paragraph end inside a loose item: keep the bullet
                    continue;
                }
                if let Some(b) = cur.take() {
                    finish_block(b, &mut out);
                }
            }
            Event::Text(t) => {
                if let Some(i) = &mut img {
                    i.1.push_str(&t);
                } else if let Some(b) = &mut cur {
                    b.push_run(&t, &link);
                }
            }
            // a code run is marked while the block is built, so the
            // `[[Name]]` scan below can leave it alone: a link in an
            // example is not navigation (the rule the index follows)
            Event::Code(t) => {
                if let Some(i) = &mut img {
                    i.1.push_str(&t);
                } else if let Some(b) = &mut cur {
                    b.push_run(&t, if link.is_empty() { CODE_RUN } else { &link });
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some(i) = &mut img {
                    i.1.push(' ');
                } else if let Some(b) = &mut cur {
                    b.push_run(" ", &link);
                }
            }
            _ => {}
        }
    }
    out
}

/// A table while its events arrive: the delimiter row's alignments, the
/// rows closed so far and the cells of the row in progress.
struct TableBuild {
    aligns: Vec<Alignment>,
    rows: Vec<Row>,
    cells: Vec<Cell>,
    /// Cells seen, the parser's padding included.
    count: usize,
}

/// Table cells one document lays out: each one is a set of live elements.
const MAX_TABLE_CELLS: usize = 4_000;

/// A column narrower than this many characters gets this much room, one
/// wider than [`COL_MAX`] no more: a lone long cell must not crush the
/// grid, and a one-letter column still needs a readable cell.
const COL_MIN: usize = 4;
const COL_MAX: usize = 48;

impl TableBuild {
    /// The finished block: every row padded to the grid, each column's
    /// share of the width weighted by its longest cell, the alignment
    /// from the delimiter row.
    fn block(self) -> Block {
        let cols = self
            .aligns
            .len()
            .max(self.rows.iter().map(|r| r.cells.len()).max().unwrap_or(0));
        let mut widest = vec![0usize; cols];
        for r in &self.rows {
            for (w, c) in widest.iter_mut().zip(&r.cells) {
                let n = c.text.chars().count();
                // bold header glyphs run wider than their count
                *w = (*w).max(if r.head { n * 6 / 5 } else { n });
            }
        }
        // every cell pays its padding: without it a short column under a
        // long header wraps that header mid-word
        let widest: Vec<usize> = widest
            .into_iter()
            .map(|w| w.clamp(COL_MIN, COL_MAX) + 2)
            .collect();
        let sum = widest.iter().sum::<usize>().max(1);
        let mut fracs: Vec<u16> = widest
            .iter()
            .map(|w| u16::try_from(w * 1000 / sum).unwrap_or(0))
            .collect();
        // the rounding remainder goes to the last column: the row is full
        let used: u16 = fracs.iter().sum();
        if let Some(last) = fracs.last_mut() {
            *last += 1000 - used;
        }
        let rows: Vec<Row> = self
            .rows
            .into_iter()
            .map(|mut r| {
                r.cells.resize_with(cols, Cell::default);
                for (i, c) in r.cells.iter_mut().enumerate() {
                    c.frac = fracs[i];
                    c.align = match self.aligns.get(i) {
                        Some(Alignment::Left) => 1,
                        Some(Alignment::Center) => 2,
                        Some(Alignment::Right) => 3,
                        _ => 0,
                    };
                }
                r
            })
            .collect();
        let text = rows
            .iter()
            .map(|r| {
                r.cells
                    .iter()
                    .map(|c| c.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .collect::<Vec<_>>()
            .join("\n");
        Block {
            kind: 6,
            text,
            spans: Vec::new(),
            rows,
        }
    }
}

/// Close a collected block: expand its `[[…]]` forms (never inside a
/// fence, where a link is an example) and drop it when the markup left
/// nothing behind - an image alone in its paragraph would otherwise
/// leave an empty shell before and after itself.
/// Code text with each tab run to the next fourth column: the renderer
/// draws a tab as one narrow glyph, which skews every table.
pub(crate) fn expand_tabs(code: &str) -> String {
    if !code.contains('\t') {
        return code.to_string();
    }
    let mut out = String::with_capacity(code.len());
    let mut col = 0;
    for c in code.chars() {
        match c {
            '\t' => {
                let n = 4 - col % 4;
                out.extend(std::iter::repeat(' ').take(n));
                col += n;
            }
            '\n' => {
                out.push(c);
                col = 0;
            }
            _ => {
                out.push(c);
                col += 1;
            }
        }
    }
    out
}

/// The schema's whole text as one code block: no heading, list or link.
fn schema_blocks(raw: &str) -> Vec<Block> {
    let mut b = Block::new(4);
    b.text = raw.to_string();
    let mut out = Vec::new();
    finish_block(b, &mut out);
    out
}

fn finish_block(mut b: Block, out: &mut Vec<Block>) {
    if b.kind == 4 {
        b.text = expand_tabs(b.text.trim_end_matches('\n'));
        b.spans = if b.text.is_empty() {
            Vec::new()
        } else {
            vec![Span {
                text: b.text.clone(),
                link: String::new(),
                rel: String::new(),
            }]
        };
    } else {
        expand_wiki_links(&mut b);
        if b.text.is_empty() {
            return;
        }
    }
    out.push(b);
}

/// `.md` link targets in order of first appearance, deduped. The
/// navigator cares where a link GOES; what it asserts rides the spans.
pub fn parse_links(raw: &str) -> Vec<String> {
    molt_engine::body_link_targets(raw)
}

/// The document without its front matter: the header is rendered as the
/// tag/relation band, never as prose (§4.10). Both sides of the preview
/// diff go through this, or every document with a header would read as
/// changed.
///
/// A block the parser REJECTS (no closing fence, oversized) is not front
/// matter and stays in the body: the index, the graph and every write
/// path read those lines as prose, and a pane that hid them would be the
/// only component pretending a header is there - the member would never
/// learn why their tags do not show.
pub fn body_of(raw: &str) -> &str {
    molt_engine::split_front_matter(raw).1
}

/// The private marker an inline-code run carries while its block is being
/// built. Cleared before the block leaves [`parse_blocks`]; no real link
/// target can collide with it.
const CODE_RUN: &str = "\u{1}";

/// Turn the readable `[[Name]]` / `[[Name|shown]]` / `[[pred::Name]]`
/// form into link runs, once the block's runs are WHOLE. It cannot be
/// done per event: an unmatched `[` makes pulldown-cmark split a double
/// bracket across several text events, so a per-event scan never sees the
/// pair. The split itself is the index's (`molt_engine::link_parts`), so
/// the pane and the graph can never disagree about what a link asserts.
fn expand_wiki_links(b: &mut Block) {
    let mut out: Vec<Span> = Vec::new();
    let push = |out: &mut Vec<Span>, text: &str, link: &str, rel: &str| {
        if text.is_empty() {
            return;
        }
        match out.last_mut() {
            Some(s) if s.link == link && s.rel == rel => s.text.push_str(text),
            _ => out.push(Span {
                text: text.to_string(),
                link: link.to_string(),
                rel: rel.to_string(),
            }),
        }
    };
    for sp in std::mem::take(&mut b.spans) {
        if sp.link == CODE_RUN {
            push(&mut out, &sp.text, "", "");
            continue;
        }
        if !sp.link.is_empty() {
            push(&mut out, &sp.text, &sp.link, &sp.rel);
            continue;
        }
        let mut rest = sp.text.as_str();
        while let Some(at) = rest.find("[[") {
            let Some(end) = rest[at + 2..].find("]]") else {
                break;
            };
            let parts = molt_engine::link_parts(&rest[at + 2..at + 2 + end]);
            // an empty display half falls back to the name: the index reads
            // `[[Name|]]` as an edge, so the pane must not read it as prose
            let shown = parts.display.unwrap_or(parts.name);
            if parts.name.is_empty() {
                // not a link after all — the brackets stay the text they are
                push(&mut out, &rest[..at + 2], "", "");
                rest = &rest[at + 2..];
                continue;
            }
            push(&mut out, &rest[..at], "", "");
            push(&mut out, shown, parts.name, parts.predicate.unwrap_or(""));
            rest = &rest[at + 2 + end + 2..];
        }
        push(&mut out, rest, "", "");
    }
    b.text = out.iter().map(|s| s.text.as_str()).collect();
    b.spans = out;
}

/// A tag with its whitespace collapsed. Nothing is stripped: the emitter
/// quotes whatever would not survive a flow sequence.
fn clean_tag(tag: &str) -> String {
    tag.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A tag reads best bare, but only a conservative shape survives a flow
/// sequence untouched - everything else is quoted rather than censored.
fn tag_literal(tag: &str) -> String {
    let bare = tag.starts_with(|c: char| c.is_ascii_alphanumeric())
        && tag.ends_with(|c: char| c.is_ascii_alphanumeric())
        && tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " _-./".contains(c));
    if bare {
        tag.to_string()
    } else {
        molt_engine::yaml_quote(tag)
    }
}

/// One half of a `[[…]]`: the brackets, the pipe and a line break would
/// end the link early, so they never enter one.
fn link_half(s: &str) -> String {
    s.chars().filter(|c| !"[]|\n\r".contains(*c)).collect::<String>().trim().to_string()
}

/// ONE link pointing at `target`, displayed as `name` - the shape both
/// authoring forms share, so a member sees the same link either way. With
/// `pred` it is the inline claim `[[pred::target|name]]`; the display half
/// is dropped where it only repeats the target. As a HEADER value the
/// emitter quotes it, or `[[…]]` in a flow sequence would read as two
/// nested sequences.
fn link_display(pred: Option<&str>, target: &str, name: &str) -> String {
    let target = link_half(target);
    let name = link_half(name);
    let lead = pred.map(|p| format!("{p}::")).unwrap_or_default();
    if name.is_empty() || name == target {
        format!("[[{lead}{target}]]")
    } else {
        format!("[[{lead}{target}|{name}]]")
    }
}

/// How many references to `hex` the document's BODY carries - the read-back
/// that decides whether an insertion landed where the grammar sees it.
fn refs_to(raw: &str, hex: &str) -> usize {
    molt_core::wiki_refs::file_refs(body_of(raw))
        .iter()
        .filter(|r| r.hex == hex)
        .count()
}

/// The link text of a file reference. Markdown's own escapes, so a
/// bracket in a file name closes nothing; the parens need none inside the
/// brackets, and a control character would end the link.
fn file_ref_text(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            '\\' | '[' | ']' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.trim().to_string()
}

/// The prefix a reference names this checksum by - the ONE derivation the
/// picker, the markup and the read-back share. `None` = the share cannot
/// be named by its content (legacy, or not hex).
#[must_use]
pub fn file_ref_hex(checksum: &str) -> Option<String> {
    let hex: String = checksum
        .trim()
        .chars()
        .take(molt_core::wiki_refs::PREFIX_MIN)
        .flat_map(char::to_lowercase)
        .collect();
    molt_core::wiki_refs::valid_hex(&hex).then_some(hex)
}

/// The markup one picked file becomes (`wiki_files_and_images.md` §3.6):
/// `![name](upload:<12 hex>)` for an image, `[name](upload:<12 hex>)` for
/// anything else. `None` where the share carries no usable checksum - a
/// legacy share the picker never offers.
#[must_use]
pub fn file_ref_markup(name: &str, kind: &str, checksum: &str) -> Option<String> {
    let hex = file_ref_hex(checksum)?;
    let text = file_ref_text(name);
    // a name that escapes to nothing still names the file - by its hex
    let text = if text.is_empty() { hex.clone() } else { text };
    let bang = if kind == "Image" { "!" } else { "" };
    Some(format!("{bang}[{text}](upload:{hex})"))
}

/// `raw` with `markup` spliced in at byte offset `at`, or `None` when the
/// offset cannot be used: past the end, off a char boundary, or inside the
/// front matter, where a link would be a header edit rather than a
/// sentence. Neighbours that are not whitespace get exactly one space.
fn splice_at(raw: &str, at: usize, markup: &str) -> Option<String> {
    let body_at = raw.len() - body_of(raw).len();
    if at < body_at || at > raw.len() || !raw.is_char_boundary(at) {
        return None;
    }
    let (head, tail) = raw.split_at(at);
    let mut out = String::with_capacity(raw.len() + markup.len() + 2);
    out.push_str(head);
    if head.chars().next_back().is_some_and(|c| !c.is_whitespace()) {
        out.push(' ');
    }
    out.push_str(markup);
    if tail.chars().next().is_some_and(|c| !c.is_whitespace()) {
        out.push(' ');
    }
    out.push_str(tail);
    Some(out)
}

/// `raw` with `markup` as a new paragraph at the end - the viewer's rule,
/// which has no caret. Only ADDS: a member's own trailing blank lines are
/// not diff noise this program invents.
fn appended(raw: &str, markup: &str) -> String {
    let mut out = raw.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.is_empty() && !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(markup);
    out.push('\n');
    out
}

/// Does this header value already carry the qualified shape - a mapping,
/// or a list of them?
fn qualified_shape(v: &serde_json::Value) -> bool {
    v.is_object() || v.as_array().is_some_and(|a| a.iter().all(serde_json::Value::is_object))
}

/// The modal's optional qualifier line, `key: value, key: value`. A value
/// of at most 18 digits stays an Integer, everything else a String - the
/// subset's own scalar rule (§4.4). `None` = the line is not readable, and
/// then nothing is written: dropping the half it understood would write a
/// relation the member did not draft.
fn parse_qualifiers(line: &str) -> Option<Vec<(String, serde_json::Value)>> {
    let mut out: Vec<(String, serde_json::Value)> = Vec::new();
    for part in line.split(',').filter(|p| !p.trim().is_empty()) {
        let (key, value) = part.split_once(':')?;
        let (key, value) = (key.trim(), value.trim());
        if !molt_engine::header_key_ok(key) || value.is_empty() {
            return None;
        }
        if out.iter().any(|(k, _)| k == key) {
            return None;
        }
        out.push((key.to_string(), qual_value(value)));
    }
    Some(out)
}

/// One qualifier value, typed by the subset's rule.
fn qual_value(text: &str) -> serde_json::Value {
    let body = text.strip_prefix('-').unwrap_or(text);
    if !body.is_empty() && body.len() <= 18 && body.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(n) = text.parse::<i64>() {
            return serde_json::Value::from(n);
        }
    }
    serde_json::Value::String(text.to_string())
}

/// `raw` with the qualified `value` added under `key`, or `None` when the
/// result would not be a header the engine reads back. The qualified twin
/// of [`with_relation`], and deliberately without its canonical fallback:
/// a qualified write that the line-wise edit gets wrong is REFUSED, so a
/// member's own formatting is never re-emitted behind their back.
fn with_qualified(raw: &str, key: &str, value: &serde_json::Value) -> Option<String> {
    let literal = molt_engine::emit_header_scalar(value);
    let Some((start, end)) = molt_engine::header_body_span(raw) else {
        // a block the engine rejected (oversized, unclosed) stays untouched
        if raw.starts_with("---\n") || raw.starts_with("---\r\n") {
            return None;
        }
        let next = format!("---\n{key}: {literal}\n---\n{raw}");
        return grew_by_value(&next, &serde_json::Map::new(), key, value).then_some(next);
    };
    let before = molt_engine::properties(raw).0?;
    let (head, lead, tail) = (raw.get(start..end)?, raw.get(..start)?, raw.get(end..)?);
    let patched = format!("{lead}{}{tail}", molt_engine::header_lines(head, key, &literal));
    grew_by_value(&patched, &before, key, value).then_some(patched)
}

/// Does `doc` say exactly what `before` said, plus `value` under `key`?
/// [`grew_by`]'s twin for a value that is not a plain string.
fn grew_by_value(
    doc: &str,
    before: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    value: &serde_json::Value,
) -> bool {
    let Some(after) = molt_engine::properties(doc).0 else {
        return false;
    };
    if after.len() != before.len() + usize::from(!before.contains_key(key)) {
        return false;
    }
    for (k, v) in before {
        if k != key && after.get(k) != Some(v) {
            return false;
        }
    }
    let mut want = molt_engine::header_value_list(before.get(key));
    want.push(value.clone());
    molt_engine::header_value_list(after.get(key)) == want
}

/// `raw` with `display` added under `key`, or `None` when the result
/// would not be a header the engine can read back.
///
/// The edit is line-wise so a member's own header keeps its order, style
/// and comments - but the PARSER is the arbiter: an edit it does not read
/// as "the same header plus this value" is thrown away for a canonical
/// re-emit, and a header it cannot read at all is never touched.
fn with_relation(raw: &str, key: &str, display: &str) -> Option<String> {
    let literal = molt_engine::yaml_quote(display);
    let Some((start, end)) = molt_engine::header_body_span(raw) else {
        // a block the engine rejected (oversized, unclosed) stays untouched
        if raw.starts_with("---\n") || raw.starts_with("---\r\n") {
            return None;
        }
        let next = format!("---\n{key}: {literal}\n---\n{raw}");
        return grew_by(&next, &serde_json::Map::new(), key, display).then_some(next);
    };
    let before = molt_engine::properties(raw).0?;
    let (head, lead, tail) = (raw.get(start..end)?, raw.get(..start)?, raw.get(end..)?);
    let patched = format!("{lead}{}{tail}", molt_engine::header_lines(head, key, &literal));
    if grew_by(&patched, &before, key, display) {
        return Some(patched);
    }
    let rebuilt = format!("{lead}{}{tail}", molt_engine::canonical_header(&before, key, display));
    grew_by(&rebuilt, &before, key, display).then_some(rebuilt)
}

/// Does `doc` say exactly what `before` said, plus `display` under `key`?
fn grew_by(
    doc: &str,
    before: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    display: &str,
) -> bool {
    grew_by_value(doc, before, key, &serde_json::Value::String(display.to_string()))
}

/// A document is open to a header when its ratified bytes are here and it
/// has none yet.
fn header_addable(d: &Doc) -> bool {
    d.loaded() && molt_engine::split_front_matter(&d.raw).0.is_none()
}

/// A document's header as ordered `key -> values` - the shape the infobox
/// diffs base against working on.
fn info_props(raw: &str) -> std::collections::BTreeMap<String, Vec<(String, String)>> {
    let Some(props) = molt_engine::properties(raw).0 else {
        return std::collections::BTreeMap::new();
    };
    props
        .iter()
        .map(|(k, v)| (k.clone(), info_values(v)))
        .collect()
}

/// How a header value READS: `[[path|Anna]]` shows "Anna", because that
/// is the half the member wrote for a human. Everything else shows itself.
fn link_shown(s: &str) -> String {
    if let Some(inner) = s.strip_prefix("[[").and_then(|r| r.strip_suffix("]]")) {
        let mut parts = inner.splitn(2, '|');
        let target = parts.next().unwrap_or(inner).trim();
        return parts
            .next()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .unwrap_or(target)
            .to_string();
    }
    molt_engine::link_target(s).unwrap_or(s).to_string()
}

/// One header value as infobox rows: `(shown, link target)`. A mapping is
/// the qualified relation's shape and reads as one row.
fn info_values(value: &serde_json::Value) -> Vec<(String, String)> {
    let scalar = |v: &serde_json::Value| -> Option<(String, String)> {
        match v {
            serde_json::Value::String(s) => Some((
                link_shown(s),
                molt_engine::link_target(s).unwrap_or_default().to_string(),
            )),
            serde_json::Value::Number(n) => Some((n.to_string(), String::new())),
            _ => None,
        }
    };
    let flat = |map: &serde_json::Map<String, serde_json::Value>| -> (String, String) {
        // the object key of a qualified relation is `to` by convention;
        // any other link-valued member still carries the row
        let link = map
            .get("to")
            .into_iter()
            .chain(map.values())
            .filter_map(|v| v.as_str())
            .find_map(molt_engine::link_target)
            .unwrap_or_default()
            .to_string();
        let shown = map
            .iter()
            .filter_map(|(k, v)| scalar(v).map(|(s, _)| format!("{k}: {s}")))
            .collect::<Vec<_>>()
            .join(" · ");
        (shown, link)
    };
    match value {
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|i| match i {
                serde_json::Value::Object(map) => Some(flat(map)),
                other => scalar(other),
            })
            .collect(),
        serde_json::Value::Object(map) => vec![flat(map)],
        other => scalar(other).into_iter().collect(),
    }
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn id_of(w: &Wiki, name: &str) -> DocId {
        w.docs
            .iter()
            .find(|d| d.name() == name)
            .map(|d| d.id)
            .expect("doc exists")
    }

    // ---- baseline ---------------------------------------------------------

    #[test]
    fn the_sample_opens_with_the_charter_as_the_only_tab() {
        let w = Wiki::sample();
        let tabs = w.tab_rows();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].label, "charter.md");
        assert!(tabs[0].active);
        assert_eq!(w.change_counts(), (0, 0, 0));
    }

    #[test]
    fn nav_rows_list_folders_alphabetically_then_root_files() {
        let w = Wiki::sample();
        let labels: Vec<String> = w.nav_rows().iter().map(|r| r.label.clone()).collect();
        assert_eq!(
            labels,
            vec![
                "decisions",
                "2026-06-14-relay.md",
                "2026-07-02-treasury.md",
                "guides",
                "onboarding-guide.md",
                "runbooks",
                "node-recovery.md",
                "charter.md",
                "glossary.md",
            ]
        );
    }

    #[test]
    fn a_closed_folder_hides_its_files() {
        let mut w = Wiki::sample();
        w.toggle_folder("decisions");
        let labels: Vec<String> = w.nav_rows().iter().map(|r| r.label.clone()).collect();
        assert!(!labels.contains(&"2026-06-14-relay.md".to_string()));
        assert!(labels.contains(&"onboarding-guide.md".to_string()));
    }

    // ---- mark vs open (items 8) -------------------------------------------

    #[test]
    fn a_single_click_marks_but_never_opens() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        w.mark(glossary);
        assert_eq!(w.marked(), Some(glossary));
        assert_eq!(w.tab_rows().len(), 1, "no tab may open on mark");
        assert_ne!(w.active_id(), Some(glossary));
    }

    #[test]
    fn the_open_route_marks_opens_and_focuses() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        w.open(glossary);
        assert_eq!(w.marked(), Some(glossary));
        assert_eq!(w.active_id(), Some(glossary));
        assert_eq!(w.tab_rows().len(), 2);
        // re-opening refocuses without duplicating the tab
        w.open(glossary);
        assert_eq!(w.tab_rows().len(), 2);
    }

    // ---- tabs (items 2, 4, 5) ---------------------------------------------

    fn three_tabs(w: &mut Wiki) -> (DocId, DocId, DocId) {
        let a = id_of(w, "charter.md");
        let b = id_of(w, "glossary.md");
        let c = id_of(w, "node-recovery.md");
        w.open(b);
        w.open(c);
        (a, b, c)
    }

    #[test]
    fn tabs_list_in_open_order() {
        let mut w = Wiki::sample();
        let (_, b, c) = three_tabs(&mut w);
        let ids: Vec<DocId> = w.tab_rows().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![id_of(&w, "charter.md"), b, c]);
    }

    #[test]
    fn prev_and_next_walk_the_open_tabs_not_the_tree() {
        let mut w = Wiki::sample();
        let (a, b, c) = three_tabs(&mut w);
        assert_eq!(w.active_id(), Some(c));
        w.step_tab(1); // wraps to the first tab
        assert_eq!(w.active_id(), Some(a));
        w.step_tab(-1); // and back
        assert_eq!(w.active_id(), Some(c));
        w.step_tab(-1);
        assert_eq!(w.active_id(), Some(b));
        // browsing keeps the navigator mark where it was (arms 🎯)
        assert_eq!(w.marked(), Some(c));
    }

    #[test]
    fn closing_the_active_tab_focuses_right_then_left() {
        let mut w = Wiki::sample();
        let (a, b, c) = three_tabs(&mut w);
        w.focus(b);
        w.close_tab(b); // right neighbor wins
        assert_eq!(w.active_id(), Some(c));
        w.close_tab(c); // no right neighbor left
        assert_eq!(w.active_id(), Some(a));
        w.close_active(); // Ctrl+W on the last tab
        assert_eq!(w.active_id(), None);
        assert!(w.tab_rows().is_empty());
    }

    #[test]
    fn close_right_and_left_of_a_tab() {
        let mut w = Wiki::sample();
        let (a, b, _c) = three_tabs(&mut w);
        w.close_right_of(b); // closes c; active was c → moves to b
        let ids: Vec<DocId> = w.tab_rows().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![a, b]);
        assert_eq!(w.active_id(), Some(b));
        w.close_left_of(b); // closes a; active b untouched
        let ids: Vec<DocId> = w.tab_rows().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![b]);
        assert_eq!(w.active_id(), Some(b));
    }

    #[test]
    fn close_all_leaves_the_honest_empty_state() {
        let mut w = Wiki::sample();
        let _ = three_tabs(&mut w);
        w.close_all();
        assert!(w.tab_rows().is_empty());
        assert_eq!(w.active_id(), None);
    }

    // ---- create / rename / move / delete (items 6, 7, 9, 10) --------------

    #[test]
    fn a_new_file_is_added_open_and_renaming() {
        let mut w = Wiki::sample();
        let id = w.new_file();
        assert_eq!(w.active_id(), Some(id));
        assert_eq!(w.renaming(), Some(id));
        let row = w
            .nav_rows()
            .into_iter()
            .find(|r| r.id == id)
            .expect("new file listed");
        assert_eq!(row.label, "untitled-1.md");
        assert_eq!(row.status, Status::Added);
        // a second one picks the next free name
        let id2 = w.new_file();
        assert_eq!(
            w.nav_rows()
                .into_iter()
                .find(|r| r.id == id2)
                .expect("second file listed")
                .label,
            "untitled-2.md"
        );
        assert_eq!(w.change_counts(), (2, 0, 0));
    }

    #[test]
    fn a_new_file_lands_in_the_marked_files_folder() {
        let mut w = Wiki::sample();
        let relay = id_of(&w, "2026-06-14-relay.md");
        w.mark(relay);
        let id = w.new_file();
        let d = w.doc(id).expect("created");
        assert_eq!(d.path, "decisions/untitled-1.md");
    }

    fn schema_wiki() -> (Wiki, DocId) {
        let mut w = Wiki::empty();
        let yaml = "# a comment\nversion: 1\ntypes:\n  - x\n---\n[[a]]\n";
        w.set_base(&[(molt_engine::ONTOLOGY_PATH.to_string(), Some(yaml.to_string()))], 1);
        let id = id_of(&w, molt_engine::ONTOLOGY_PATH);
        w.open(id);
        (w, id)
    }

    #[test]
    fn the_schema_previews_as_one_code_block_without_header_or_links() {
        let (w, id) = schema_wiki();
        let blocks = w.preview(id);
        assert_eq!(blocks.len(), 1, "{blocks:?}");
        assert_eq!(blocks[0].0.kind, 4);
        assert_eq!(blocks[0].0.text, "# a comment\nversion: 1\ntypes:\n  - x\n---\n[[a]]");
        assert!(w.infobox(id).is_empty());
        assert!(w.links(id).is_empty());
        assert!(!w.can_write_header() && !w.can_write_body());
    }

    #[test]
    fn the_schema_keeps_its_path() {
        let (mut w, id) = schema_wiki();
        w.rename_start(id);
        assert_eq!(w.renaming(), None);
        assert!(w.rename_commit(id, "other").is_err());
        let f = w.new_folder();
        assert!(w.move_to(id, Some(&f)).is_err());
        assert_eq!(w.doc(id).expect("doc").path, molt_engine::ONTOLOGY_PATH);
    }

    #[test]
    fn rename_appends_md_and_refuses_collisions() {
        let mut w = Wiki::sample();
        let relay = id_of(&w, "2026-06-14-relay.md");
        w.rename_commit(relay, "relay-decision")
            .expect("rename works");
        let d = w.doc(relay).expect("doc");
        assert_eq!(d.path, "decisions/relay-decision.md");
        assert_eq!(d.status(), Status::Modified);
        let treasury = id_of(&w, "2026-07-02-treasury.md");
        assert!(w.rename_commit(treasury, "relay-decision.md").is_err());
        assert!(w.rename_commit(relay, "  ").is_err());
    }

    #[test]
    fn a_rename_back_to_the_base_path_is_unchanged_again() {
        let mut w = Wiki::sample();
        let relay = id_of(&w, "2026-06-14-relay.md");
        w.rename_commit(relay, "x").expect("rename");
        w.rename_commit(relay, "2026-06-14-relay.md")
            .expect("rename back");
        assert_eq!(w.doc(relay).expect("doc").status(), Status::Unchanged);
    }

    #[test]
    fn move_rewrites_the_folder_and_refuses_collisions() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        w.move_to(glossary, Some("decisions")).expect("move works");
        assert_eq!(w.doc(glossary).expect("doc").path, "decisions/glossary.md");
        assert_eq!(w.doc(glossary).expect("doc").status(), Status::Modified);
        w.move_to(glossary, None).expect("move back to root");
        assert_eq!(w.doc(glossary).expect("doc").status(), Status::Unchanged);
        // collision: a glossary.md already sits in decisions/ — the move is
        // refused and the path stays untouched
        let id = w.new_file();
        w.rename_commit(id, "glossary-2").expect("rename");
        w.move_to(id, Some("decisions")).expect("move");
        w.rename_commit(id, "glossary").expect("rename in folder");
        assert!(w.move_to(glossary, Some("decisions")).is_err());
        assert_eq!(w.doc(glossary).expect("doc").path, "glossary.md");
    }

    #[test]
    fn deleting_a_base_doc_is_a_pending_change_not_a_disappearance() {
        let mut w = Wiki::sample();
        let charter = id_of(&w, "charter.md");
        w.delete(charter);
        // the tab closed, the row stays — struck red
        assert!(w.tab_rows().is_empty());
        let row = w
            .nav_rows()
            .into_iter()
            .find(|r| r.id == charter)
            .expect("deleted doc stays listed");
        assert_eq!(row.status, Status::Deleted);
        assert_eq!(w.change_counts(), (0, 0, 1));
        // and it no longer opens
        w.open(charter);
        assert_eq!(w.active_id(), None);
    }

    #[test]
    fn deleting_an_added_doc_removes_it_entirely() {
        let mut w = Wiki::sample();
        let id = w.new_file();
        w.delete(id);
        assert!(w.nav_rows().iter().all(|r| r.id != id));
        assert_eq!(w.change_counts(), (0, 0, 0));
    }

    // ---- edits + diff (item 10) -------------------------------------------

    #[test]
    fn an_edit_marks_modified_and_a_revert_clears_it() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        let base = w.doc(glossary).expect("doc").raw.clone();
        w.set_raw(glossary, &format!("{base}\n\nA new paragraph."));
        assert_eq!(w.doc(glossary).expect("doc").status(), Status::Modified);
        w.set_raw(glossary, &base);
        assert_eq!(w.doc(glossary).expect("doc").status(), Status::Unchanged);
    }

    #[test]
    fn the_preview_diff_marks_added_changed_and_removed_blocks() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        let base = w.doc(glossary).expect("doc").raw.clone();
        // three edits far apart, so each diff op stays pure: change one
        // bullet, insert another mid-list, drop the last one
        let edited = base
            .replace(
                "- Seal - the moment a proposal reaches the threshold and becomes canon.",
                "- Seal - the m-of-n moment a change becomes canon.",
            )
            .replace(
                "- Threshold - our 3-of-4 rule",
                "- Consensus - agreement made countable.\n- Threshold - our 3-of-4 rule",
            )
            .replace(
                "\n- Patch - one gated change on the chain, like a commit.",
                "",
            );
        w.set_raw(glossary, &edited);
        let pv = w.preview(glossary);
        assert!(
            pv.iter().any(|(b, s)| *s == BlockStatus::Changed
                && b.text.contains("m-of-n")),
            "the edited bullet is Changed: {pv:?}"
        );
        assert!(
            pv.iter().any(|(b, s)| *s == BlockStatus::Removed
                && b.text.contains("Patch")),
            "the dropped bullet stays visible as a Removed ghost: {pv:?}"
        );
        assert!(
            pv.iter().any(|(b, s)| *s == BlockStatus::Added
                && b.text.contains("Consensus")),
            "the inserted bullet is Added: {pv:?}"
        );
        assert!(
            pv.iter().any(|(_, s)| *s == BlockStatus::Same),
            "untouched blocks stay Same"
        );
    }

    #[test]
    fn an_added_docs_preview_is_all_added() {
        let mut w = Wiki::sample();
        let id = w.new_file();
        assert!(w.preview(id).iter().all(|(_, s)| *s == BlockStatus::Added));
    }

    // ---- markdown pseudo-render -------------------------------------------

    #[test]
    fn a_pipe_table_is_one_block_with_its_rows_and_cells() {
        let blocks = parse_blocks(
            "Intro.\n\n| Partner | Kanal |\n|:---|---:|\n| VDDM-Verticals | [[Kafka]] |\n| [[GEOS]] | GEOS-MQ mit Mapping auf ein internes Kafka-Event |\n\nAfter.\n",
        );
        let kinds: Vec<u8> = blocks.iter().map(|b| b.kind).collect();
        assert_eq!(kinds, vec![2, 6, 2]);
        let t = &blocks[1];
        assert_eq!(t.rows.len(), 3);
        assert!(t.rows[0].head && !t.rows[1].head);
        let head: Vec<&str> = t.rows[0].cells.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(head, ["Partner", "Kanal"]);
        // a [[link]] in a cell is navigation
        assert_eq!(t.rows[1].cells[1].spans[0].link, "Kafka");
        assert_eq!(t.rows[2].cells[0].text, "GEOS");
        // the delimiter row's alignment: left, right
        assert_eq!(t.rows[0].cells[0].align, 1);
        assert_eq!(t.rows[0].cells[1].align, 3);
        // the wider column gets more room; the shares fill the row
        let f: Vec<u16> = t.rows[2].cells.iter().map(|c| c.frac).collect();
        assert!(f[1] > f[0], "{f:?}");
        assert_eq!(f.iter().sum::<u16>(), 1000);
        assert_eq!(t.rows[0].cells[0].frac, f[0], "one share per column");
        // the flat text keeps the diff honest; the runs live in the cells
        assert_eq!(
            t.text,
            "Partner | Kanal\nVDDM-Verticals | Kafka\nGEOS | GEOS-MQ mit Mapping auf ein internes Kafka-Event"
        );
        assert!(t.spans.is_empty());
    }

    #[test]
    fn a_long_header_over_short_cells_keeps_room_for_its_bold_glyphs() {
        let blocks =
            parse_blocks("| Verfügbarkeit | Name |\n|---|---|\n| 100 % | Jannik Morgenschweis |\n");
        let f: Vec<u16> = blocks[0].rows[0].cells.iter().map(|c| c.frac).collect();
        // 13 header glyphs weigh 15, plus the padding: 17 of 39
        assert!(f[0] >= 400, "{f:?}");
        assert_eq!(f.iter().sum::<u16>(), 1000);
    }

    /// A document lays out at most [`MAX_TABLE_CELLS`] cells; a table past
    /// that shows its source text.
    #[test]
    fn a_table_past_the_cell_budget_shows_as_plain_text() {
        let cols = 500;
        let wide = format!("|{}\n|{}\n{}", "a|".repeat(cols), "-|".repeat(cols), "|b|\n".repeat(500));
        assert!(wide.len() < 5_000, "a small source");
        let blocks = parse_blocks(&format!("Intro.\n\n{wide}\nAfter.\n"));
        let kinds: Vec<u8> = blocks.iter().map(|b| b.kind).collect();
        assert_eq!(kinds, vec![2, 4, 2]);
        assert_eq!(blocks[1].text, wide.trim_end());
        assert!(blocks[1].rows.is_empty());
    }

    /// The budget is the document's, not one table's; a later table that
    /// still fits stays a grid.
    #[test]
    fn the_cell_budget_covers_the_whole_document() {
        let table = format!("| A | B |\n|---|---|\n{}\n", "| 1 | 2 |\n".repeat(999));
        let doc = format!("{}| A |\n|---|\n| 1 |\n", table.repeat(3));
        let blocks = parse_blocks(&doc);
        let kinds: Vec<u8> = blocks.iter().map(|b| b.kind).collect();
        assert_eq!(kinds, vec![6, 6, 4, 4], "2000 cells each, then the budget is spent");
        let cells: usize = blocks.iter().flat_map(|b| &b.rows).map(|r| r.cells.len()).sum();
        assert_eq!(cells, MAX_TABLE_CELLS);
    }

    /// No block kind yields more blocks than its source has lines.
    #[test]
    fn blocks_grow_with_the_source_only() {
        for line in ["# a\n", "- a\n", "> a\n\n", "- - - - a\n", "1. a\n", "[a]: b.md\n", "a\n\n"] {
            let doc = line.repeat(2_000);
            let blocks = parse_blocks(&doc);
            assert!(blocks.len() <= doc.lines().count(), "{line:?}: {}", blocks.len());
            let spans: usize = blocks.iter().map(|b| b.spans.len()).sum();
            assert!(spans <= doc.len(), "{line:?}: {spans}");
        }
    }

    /// A document rewritten from top to bottom still previews at once.
    #[test]
    fn a_whole_rewrite_previews_in_bounded_time() {
        let lines = |tag: &str| (0..20_000).map(|i| format!("# {tag}{i}\n")).collect::<String>();
        let mut w = Wiki::sample();
        let id = id_of(&w, "glossary.md");
        let d = w.doc_mut(id).expect("doc");
        d.base.as_mut().expect("base").raw = Some(lines("a"));
        d.raw = lines("b");
        let t = std::time::Instant::now();
        assert_eq!(w.preview(id).len(), 20_000);
        assert!(t.elapsed() < std::time::Duration::from_secs(10), "{:?}", t.elapsed());
    }

    /// A name the engine refuses to propose is refused at the rename.
    #[test]
    fn a_rename_refuses_a_name_the_engine_would_not_propose() {
        let mut w = Wiki::sample();
        let id = id_of(&w, "glossary.md");
        for name in [".hidden", "a\u{7}b"] {
            assert!(w.rename_commit(id, name).is_err(), "{name:?}");
            assert!(w.rename_folder_commit("decisions", name).is_err(), "{name:?}");
        }
        assert_eq!(w.doc(id).expect("doc").path, "glossary.md");
        let add = "diff --git a/.x/a.md b/.x/a.md\nnew file mode 100644\n--- /dev/null\n+++ b/.x/a.md\n@@ -0,0 +1 @@\n+a\n";
        assert_eq!(w.rescue_patch(add), (0, 1));
    }

    #[test]
    fn a_short_table_row_is_padded_to_the_grid() {
        let blocks = parse_blocks("| A | B | C |\n|---|---|---|\n| 1 |\n");
        assert_eq!(blocks.len(), 1);
        let t = &blocks[0];
        assert_eq!(t.rows[1].cells.len(), 3);
        assert_eq!(t.rows[1].cells[2].text, "");
        assert_eq!(t.rows[1].cells[2].frac, t.rows[0].cells[2].frac);
    }

    #[test]
    fn parse_blocks_maps_the_five_kinds() {
        let blocks = parse_blocks(
            "# Title\n\nA paragraph.\n\n## Section\n\n- bullet one\n- bullet two\n\n```\ncode line\n```",
        );
        let kinds: Vec<u8> = blocks.iter().map(|b| b.kind).collect();
        assert_eq!(kinds, vec![0, 2, 1, 3, 3, 4]);
        assert_eq!(blocks[0].text, "Title");
        assert_eq!(blocks[3].text, "bullet one");
        assert_eq!(blocks[5].text, "code line");
    }

    #[test]
    fn an_upload_image_is_its_own_block_and_carries_the_destination() {
        let blocks =
            parse_blocks("Intro.\n\n![Netzdiagramm](upload:3f9a2c1b7e04)\n\nAfter.\n");
        let kinds: Vec<u8> = blocks.iter().map(|b| b.kind).collect();
        assert_eq!(kinds, vec![2, 5, 2]);
        assert_eq!(blocks[1].text, "Netzdiagramm");
        assert_eq!(blocks[1].spans.len(), 1);
        assert_eq!(blocks[1].spans[0].link, "upload:3f9a2c1b7e04");
    }

    #[test]
    fn an_upload_image_beside_prose_splits_the_paragraph_and_keeps_both_halves() {
        let blocks = parse_blocks("See ![Plan](upload:aaaaaaaaaaaa) for the layout.");
        let kinds: Vec<u8> = blocks.iter().map(|b| b.kind).collect();
        assert_eq!(kinds, vec![2, 5, 2]);
        assert_eq!(blocks[0].text, "See ");
        assert_eq!(blocks[2].text, " for the layout.");
    }

    #[test]
    fn an_upload_link_stays_a_span_with_its_destination() {
        let blocks = parse_blocks("Read [Bericht Q3](upload:3f9a2c1b7e04) today.");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].text, "Read Bericht Q3 today.");
        let file: Vec<&Span> = blocks[0]
            .spans
            .iter()
            .filter(|s| s.link.starts_with("upload:"))
            .collect();
        assert_eq!(file.len(), 1);
        assert_eq!(file[0].text, "Bericht Q3");
        assert_eq!(file[0].link, "upload:3f9a2c1b7e04");
    }

    #[test]
    fn a_foreign_image_still_flattens_into_its_paragraph() {
        let blocks = parse_blocks("Look ![shot](https://x.example/a.png) here.");
        assert_eq!(blocks.len(), 1, "only an upload: image gets a block");
        assert_eq!(blocks[0].kind, 2);
        assert_eq!(blocks[0].text, "Look shot here.");
    }

    #[test]
    fn an_upload_image_inside_a_link_stays_inside_it() {
        // splitting there would break the enclosing run apart
        let blocks = parse_blocks("[![alt](upload:aaaaaaaaaaaa)](charter.md)");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].spans[0].link, "charter.md");
    }

    #[test]
    fn an_upload_reference_inside_a_fence_is_no_reference() {
        let blocks = parse_blocks("```\n![a](upload:3f9a2c1b7e04)\n```\n");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].kind, 4);
    }

    #[test]
    fn inline_markup_flattens_and_links_are_collected() {
        let blocks = parse_blocks("Read [charter](charter.md) and `code` now.");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].text, "Read charter and code now.");
        assert_eq!(
            parse_links("See [a](charter.md), [b](glossary.md), [a again](charter.md), [web](https://x.example)"),
            vec!["charter.md".to_string(), "glossary.md".to_string()]
        );
    }

    #[test]
    fn the_sample_docs_render_their_links() {
        let w = Wiki::sample();
        let charter = id_of(&w, "charter.md");
        let links = w.links(charter);
        assert!(links.contains(&"decisions/2026-07-02-treasury.md".to_string()));
        assert!(links.contains(&"glossary.md".to_string()));
    }

    // ---- the engine base lands (shared_memory_real.md WP-C) ----------------

    /// The folded base replaces the sample: an empty wiki fills from the
    /// engine read, a moved base recolors local work instead of dropping
    /// it, and ids stay stable across refreshes (the nav/tab state hangs
    /// off them).
    /// `knowledge_base_scale.md` §4.10: the VIEWER shows the front matter
    /// as an infobox and drops it from the prose; a link-valued property
    /// carries its target, so the row is as clickable as a body link. The
    /// editor is untouched - it keeps the raw header.
    #[test]
    fn the_header_becomes_an_infobox_and_leaves_the_prose() {
        let mut w = Wiki::empty();
        let doc = "---\ntype: person\nworks_at: \"[[Acme]]\"\nknows: [\"[[Bea]]\", \"[[Cara]]\"]\nborn: 1975\n---\n# Anna\n\nShe builds things.\n";
        w.set_base(
            &[
                ("anna.md".to_string(), Some(doc.to_string())),
                ("Acme.md".to_string(), Some("# Acme\n".to_string())),
            ],
            1,
        );
        let id = w.docs.iter().find(|d| d.path == "anna.md").expect("anna").id;
        w.open(id);

        // the prose no longer carries the header
        let blocks = w.preview(id);
        assert!(
            !blocks.iter().any(|(b, _)| b.text.contains("type:")
                || b.text.contains("works_at")
                || b.text.starts_with("---")),
            "the header leaked into the prose: {:?}",
            blocks.iter().map(|(b, _)| &b.text).collect::<Vec<_>>()
        );
        assert!(
            blocks.iter().any(|(b, _)| b.text == "Anna"),
            "…but the heading below it stays"
        );

        // …and it reads as the header band's rows instead
        let rows = w.infobox(id);
        let by_key = |k: &str| -> Vec<&InfoRow> {
            rows.iter().filter(|r| r.key == k).collect()
        };
        assert_eq!(by_key("type")[0].value, "person");
        assert_eq!(by_key("type")[0].link, "", "a plain value is no link");
        assert_eq!(by_key("born")[0].value, "1975");
        let works = by_key("works_at");
        assert_eq!(works[0].value, "Acme", "the brackets are markup, not text");
        assert_eq!(works[0].link, "Acme", "…and the row points at the document");
        let knows = by_key("knows");
        assert_eq!(knows.len(), 2, "one row per value");
        // EVERY row names its key: a row is a chip of its own now, and a
        // chip without its predicate says nothing. The blank continuation
        // was the vertical table's alignment trick.
        assert_eq!(knows[1].key, "knows");
        assert_eq!(knows[1].value, "Cara");

        // the editor's buffer is the raw document, header included
        assert!(w.doc(id).expect("doc").raw.starts_with("---\n"));

        // a header outside the subset simply has no rows
        let mut w2 = Wiki::empty();
        w2.set_base(
            &[("bad.md".to_string(), Some("---\n- a list\n---\n# B\n".to_string()))],
            1,
        );
        let bad = w2.docs.first().expect("bad.md").id;
        assert!(w2.infobox(bad).is_empty());
    }

    /// **A document whose ratified bytes are not fetched is UNCHANGED,
    /// not new.** The lazy base (§4.10) holds metadata for every page and
    /// content only for what the member looked at or touched; reading a
    /// missing content as "no base" would paint the whole wiki green and
    /// propose it back to the republic.
    #[test]
    fn an_unfetched_document_is_unchanged_and_never_proposed() {
        let mut w = Wiki::empty();
        // metadata only, as `wiki_list` delivers it
        w.set_base(
            &[
                ("a.md".to_string(), None),
                ("dir/b.md".to_string(), None),
            ],
            1,
        );
        w.set_all_folders(true); // base folders start closed
        assert_eq!(w.nav_rows().len(), 3, "two documents and their folder");
        let a = w.docs.iter().find(|d| d.path == "a.md").expect("a.md");
        assert_eq!(a.status(), Status::Unchanged, "unfetched is not Added");
        assert!(!a.loaded());
        assert_eq!(w.build_patch(), None, "nothing to propose");
        assert!(w.unloaded_changes().is_empty(), "…and nothing is pending");

        // opening it asks for the bytes…
        let id = a.id;
        w.open(id);
        assert_eq!(w.wants_content().as_deref(), Some("a.md"));
        assert!(
            w.preview(id).iter().all(|(_, st)| *st == BlockStatus::Same),
            "an unfetched document colours nothing"
        );

        // …and when they arrive the document follows them
        w.load_base("a.md", "alpha\n");
        assert_eq!(w.wants_content(), None, "nothing else is missing");
        let a = w.docs.iter().find(|d| d.path == "a.md").expect("a.md");
        assert_eq!(a.raw, "alpha\n");
        assert_eq!(a.status(), Status::Unchanged);

        // a DELETE from the navigator touches a document nobody opened:
        // the patch needs its ratified text, so the model says so instead
        // of building a patch over bytes it does not hold
        let b_id = w.docs.iter().find(|d| d.path == "dir/b.md").expect("b").id;
        w.delete(b_id);
        assert_eq!(w.unloaded_changes(), vec!["dir/b.md".to_string()]);
        assert_eq!(w.build_patch(), None, "no patch over unheld bytes");
        assert_eq!(w.wants_content().as_deref(), Some("dir/b.md"));
        w.load_base("dir/b.md", "beta\n");
        assert!(w.unloaded_changes().is_empty());
        let patch = w.build_patch().expect("now it can be built");
        assert!(patch.contains("deleted file mode"), "{patch}");
        assert!(patch.contains("-beta"), "the deletion carries its content");

        // a base that MOVED drops what we held: the bytes may have moved too
        w.set_base(&[("a.md".to_string(), None)], 2);
        let a = w.docs.iter().find(|d| d.path == "a.md").expect("a.md");
        assert!(!a.loaded(), "a new revision invalidates the cached content");
    }

    /// **Bytes are fetched under the BASE path, never the working one.**
    /// A rename made in the navigator moves `Doc.path` while the ratified
    /// counterpart still sits at the old one; asking the engine for the
    /// NEW path gets an unknown-path error, and `load_base` (keyed on the
    /// base path) could not land the reply anyway - the vote then refused
    /// forever.
    #[test]
    fn unfetched_bytes_are_wanted_under_the_base_path_not_the_working_one() {
        let mut w = Wiki::empty();
        w.set_base(&[("a.md".to_string(), None)], 1);
        let id = w.docs.first().expect("a.md").id;

        // renamed without ever being opened: still Modified, still unloaded
        w.rename_commit(id, "b.md").expect("rename");
        assert_eq!(w.unloaded_changes(), vec!["a.md".to_string()]);
        assert_eq!(w.wants_content().as_deref(), Some("a.md"));

        // …and ONCE: while the bytes are in flight every sync used to ask
        // again (F5), 45 `wiki_get` round trips in a 60-interaction flow
        assert_eq!(w.wants_content(), None, "the request is still in flight");
        w.open(id);
        assert_eq!(w.wants_content(), None, "opening it does not re-ask");

        w.load_base("a.md", "alpha\n");
        assert!(w.unloaded_changes().is_empty(), "the reply landed");
        let patch = w.build_patch().expect("a rename is a patch");
        assert!(patch.contains("rename from a.md"), "{patch}");
        assert!(patch.contains("rename to b.md"), "{patch}");
    }

    /// **A queued vote is the changeset it was fired over.** It survives
    /// the wait for the bytes and dies the moment the member changes
    /// something else - signing a changeset nobody looked at is the one
    /// outcome worse than a refused click.
    #[test]
    fn a_queued_vote_survives_the_wait_and_dies_on_a_new_change() {
        let mut w = Wiki::empty();
        w.set_base(&[("a.md".to_string(), None)], 1);
        let id = w.docs.first().expect("a.md").id;
        w.delete(id);
        assert!(!w.vote_pending(), "nothing is queued yet");

        w.queue_vote();
        assert!(w.vote_pending());
        // the bytes arriving are not a change: the vote still stands
        w.load_base("a.md", "alpha\n");
        assert!(w.vote_pending());

        // …but any further action is a different changeset
        w.undo().expect("undo the deletion");
        assert!(!w.vote_pending(), "a changed changeset cancels the vote");

        // and it fires exactly once
        w.delete(id);
        w.queue_vote();
        assert!(w.vote_pending());
        w.clear_vote();
        assert!(!w.vote_pending(), "a fired vote does not fire twice");
    }

    /// **The bytes of a document are asked for ONCE per attempt**
    /// (`docs_archive/ui/wiki_pane_performance.md` F5). `wants_content` used to be
    /// stateless, so every face sync re-asked for a fetch already running:
    /// 45 `wiki_get` round trips in a 60-interaction flow, each reply
    /// re-syncing the face. A failure and a base that moved make the path
    /// askable again; an arrival ends it.
    #[test]
    fn the_bytes_of_a_document_are_asked_for_once_per_attempt() {
        let mut w = Wiki::empty();
        w.set_base(
            &[("a.md".to_string(), None), ("b.md".to_string(), None)],
            1,
        );
        let a = w.docs.iter().find(|d| d.path == "a.md").expect("a.md").id;
        w.open(a);
        assert_eq!(w.wants_content().as_deref(), Some("a.md"));
        assert_eq!(w.wants_content(), None, "a flight in progress is not re-asked");

        // a second changed document is a different path, and asked for
        let b = w.docs.iter().find(|d| d.path == "b.md").expect("b.md").id;
        w.delete(b);
        assert_eq!(w.wants_content().as_deref(), Some("b.md"));
        assert_eq!(w.wants_content(), None);

        // the fetch gave up: the path is askable again
        w.content_failed("a.md");
        assert_eq!(w.wants_content().as_deref(), Some("a.md"));
        assert_eq!(w.wants_content(), None);

        // …and the bytes arriving end it for good
        w.load_base("a.md", "alpha\n");
        w.load_base("b.md", "beta\n");
        assert_eq!(w.wants_content(), None, "nothing is missing any more");
    }

    /// A base that MOVED drops the bytes this node held, so every request
    /// in flight belongs to the old revision - and every path is asked for
    /// again rather than waiting on an answer that can no longer land.
    #[test]
    fn a_moved_base_asks_again_for_the_bytes_it_dropped() {
        let mut w = Wiki::empty();
        w.set_base(&[("a.md".to_string(), None)], 1);
        let a = w.docs.first().expect("a.md").id;
        w.open(a);
        assert_eq!(w.wants_content().as_deref(), Some("a.md"));

        w.set_base(&[("a.md".to_string(), None)], 2);
        assert_eq!(
            w.wants_content().as_deref(),
            Some("a.md"),
            "a new revision re-asks"
        );

        // the VOTE click distrusts the flight too (§4.10): it is what the
        // member is waiting on
        w.requeue_content();
        assert_eq!(w.wants_content().as_deref(), Some("a.md"));
    }

    /// **The pane's rendered face is keyed on the document's BYTES.** The
    /// blocks, the infobox and the link list are rebuilt when this key
    /// moves and never otherwise (F4) - so a mark, a folder toggle or a
    /// second tab must not move it.
    #[test]
    fn the_face_key_follows_the_active_documents_bytes() {
        let mut w = Wiki::empty();
        w.set_base(
            &[
                ("a.md".to_string(), Some("# A\n".to_string())),
                ("b.md".to_string(), Some("# B\n".to_string())),
            ],
            1,
        );
        assert_eq!(w.face_key(), None, "no document, no face");
        let a = w.docs.iter().find(|d| d.path == "a.md").expect("a.md").id;
        let b = w.docs.iter().find(|d| d.path == "b.md").expect("b.md").id;
        w.open(a);
        let key = w.face_key().expect("an open document has a face");

        w.mark(b);
        w.set_all_folders(true);
        assert_eq!(w.face_key(), Some(key), "a navigator verb renders nothing new");

        w.set_raw(a, "# A\n\nmore\n");
        let edited = w.face_key().expect("still open");
        assert_ne!(edited, key, "a keystroke does");
        w.open(b);
        assert_ne!(w.face_key(), Some(edited), "…and so does another document");
    }

    /// **A folder-only changeset has nothing to propose - and must keep
    /// the folder.** A git patch names FILES (git has no empty directory),
    /// so `build_patch` is `None`; the vote path used to read that as
    /// "changes cancel out" and `revert_all` the member's folder away.
    #[test]
    fn a_folder_only_change_has_no_patch_and_keeps_the_folder() {
        let mut w = Wiki::empty();
        w.set_base(&[("a.md".to_string(), Some("alpha\n".to_string()))], 1);
        let name = w.new_folder();

        // the panel shows work…
        assert_eq!(w.stack_len(), 1, "the folder is on the stack");
        // …but there is nothing a git patch can carry
        assert!(
            w.build_patch().is_none(),
            "an empty folder is not expressible as a patch"
        );
        assert_eq!(
            w.empty_added_folders(),
            vec![name.clone()],
            "…and the vote path can SAY which folder it was"
        );

        // this is what the old path did, and why the folder vanished
        w.revert_all();
        assert!(
            !w.nav_rows().iter().any(|r| r.label == name),
            "revert_all is the wrong answer here - it drops the folder"
        );

        // a document IN the folder makes it a real change
        let mut w = Wiki::empty();
        w.set_base(&[("a.md".to_string(), Some("alpha\n".to_string()))], 1);
        let name = w.new_folder();
        let id = w.new_file();
        w.move_to(id, Some(&name)).expect("move into the folder");
        assert!(
            w.empty_added_folders().is_empty(),
            "the folder holds a document now"
        );
        let patch = w.build_patch().expect("a document is a patch");
        assert!(patch.contains(&format!("b/{name}/")), "{patch}");
    }

    /// The member asked for TAGS, so they get tags - not a raw editor
    /// with YAML typed into it. The header is written whole and the pane
    /// stays in the viewer.
    #[test]
    fn tagging_a_document_writes_its_header_and_keeps_the_viewer() {
        let mut w = Wiki::empty();
        w.set_base(&[("a.md".to_string(), Some("# A\n".to_string()))], 1);
        let id = w.docs.first().expect("a.md").id;
        w.open(id);
        assert!(w.infobox(id).is_empty(), "no header, no infobox");

        assert!(w.set_tags(id, &["gruender".into(), "berlin".into()]));
        assert_eq!(
            w.doc(id).expect("open").raw,
            "---\ntags: [gruender, berlin]\n---\n# A\n"
        );
        assert!(!w.editing, "tags are written FOR the member, not by them");
        assert!(!w.can_add_tags(), "the document has a header now");

        // …and the viewer reads them back as tag rows
        let rows = w.infobox(id);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].key, "tags");
        assert_eq!(rows[0].value, "gruender");
        assert!(rows[0].hue >= 0 && rows[1].hue >= 0, "tag rows carry a hue");

        // blank and duplicate entries are noise, not tags
        let mut w2 = Wiki::empty();
        w2.set_base(&[("b.md".to_string(), Some("# B\n".to_string()))], 1);
        let id2 = w2.docs.first().expect("b.md").id;
        w2.open(id2);
        assert!(!w2.set_tags(id2, &["  ".into()]), "nothing to write");
        assert!(w2.set_tags(id2, &["x".into(), " x ".into(), "y".into()]));
        assert_eq!(w2.doc(id2).expect("open").raw, "---\ntags: [x, y]\n---\n# B\n");
    }

    /// The pill colour is the tag's own, and the same tag is the same
    /// colour however it was typed - otherwise two spellings of one tag
    /// read as two different things.
    #[test]
    fn a_tags_colour_follows_the_tag_and_ignores_its_case() {
        assert_eq!(tag_hue("Berlin"), tag_hue("berlin"));
        assert_eq!(tag_hue("BERLIN"), tag_hue("berlin"));
        assert_ne!(tag_hue("berlin"), tag_hue("gruender"));
        for t in ["a", "berlin", "gruender", "", "ümlaut"] {
            assert!(tag_hue(t) < 360, "{t} left the hue circle");
        }
    }

    /// A semantic link lands in the header, under the relation the member
    /// switched on - that is what makes it a typed edge for the index and
    /// not just another sentence.
    #[test]
    fn a_semantic_link_writes_the_relation_into_the_header() {
        let mut w = Wiki::empty();
        w.set_base(
            &[
                ("a.md".to_string(), Some("# A\n".to_string())),
                ("who/petra.md".to_string(), Some("# Petra\n".to_string())),
            ],
            1,
        );
        let id = w.docs.first().expect("a.md").id;
        w.open(id);

        w.link_open("");
        w.set_link_header(true);
        assert!(!w.link_ready(), "no target, no link");
        w.set_link_target("who/petra.md");
        assert_eq!(w.link_name(), "Petra", "the name follows the target's title");
        assert!(!w.link_ready(), "no relation, no link");
        w.link_toggle("is_a");
        assert!(w.link_ready());
        assert!(w.link_commit());
        assert_eq!(
            w.doc(id).expect("open").raw,
            "---\nis_a: \"[[who/petra.md|Petra]]\"\n---\n# A\n"
        );

        // the same key again: it GROWS, it does not lose what it said
        w.link_open("a.md");
        w.set_link_header(true);
        w.set_link_target("who/petra.md");
        w.set_link_name("Petra Again");
        w.link_toggle("is_a");
        assert!(w.link_commit());
        assert_eq!(
            w.doc(id).expect("open").raw,
            "---\nis_a:\n  - \"[[who/petra.md|Petra]]\"\n  - \"[[who/petra.md|Petra Again]]\"\n---\n# A\n"
        );

        // …and a third lands on the block list rather than beside it
        w.link_open("");
        w.set_link_header(true);
        w.set_link_target("who/petra.md");
        w.set_link_name("Third");
        w.link_toggle("is_a");
        assert!(w.link_commit());
        assert!(
            w.doc(id).expect("open").raw.contains("  - \"[[who/petra.md|Third]]\"\n---\n"),
            "{}",
            w.doc(id).expect("open").raw
        );
    }

    /// The relation vocabulary is content, not a schema - but a key the
    /// header subset would reject must never be written, or the document
    /// silently loses ALL its properties.
    #[test]
    fn a_relation_key_outside_the_subset_never_reaches_a_header() {
        let mut w = Wiki::empty();
        w.set_base(&[("a.md".to_string(), Some("# A\n".to_string()))], 1);
        let id = w.docs.first().expect("a.md").id;
        w.open(id);
        w.link_open("a.md");
        w.set_link_header(true);

        for bad in ["1st", "has space", "", "ümlaut"] {
            w.set_link_custom(bad);
            assert!(!w.link_add_custom(), "{bad} is not a key of the subset");
        }
        w.set_link_custom("lives_in");
        assert!(w.link_add_custom());
        assert!(
            w.link_relations().iter().any(|(k, on)| k == "lives_in" && *on),
            "the republic's own relation joins the offer, switched on"
        );

        w.set_link_target("a.md");
        assert!(w.link_commit());
        let raw = &w.doc(id).expect("open").raw;
        assert!(raw.starts_with("---\nlives_in: "), "{raw}");
        // the engine reads it back: a header it rejects has no properties
        assert!(
            molt_engine::properties(raw).0.is_some_and(|m| m.contains_key("lives_in")),
            "the subset must accept what we wrote: {raw}"
        );
    }

    /// The decision (`wiki_semantic_gaps.md` §6) puts a relation in the
    /// sentence that asserts it, so the modal's DEFAULT write is inline -
    /// and it has to produce the edge a header key would.
    #[test]
    fn the_modals_default_write_lands_in_the_prose_and_produces_the_edge() {
        let mut w = Wiki::empty();
        w.set_base(
            &[
                ("a.md".to_string(), Some("# A\n\nAnna works here.\n".to_string())),
                ("acme.md".to_string(), Some("# Acme\n".to_string())),
            ],
            1,
        );
        let id = w.docs.first().expect("a.md").id;
        w.open(id);

        w.link_open("");
        w.set_link_target("acme.md");
        w.link_toggle("works_at");
        assert!(w.link_ready(), "an inline claim needs no readable header");
        assert!(w.link_commit());
        assert_eq!(
            w.doc(id).expect("open").raw,
            "# A\n\nAnna works here.\n\n[[works_at::acme.md|Acme]]\n",
            "no editor, no caret: a new paragraph at the end of the body"
        );
        // …and the INDEX reads back exactly the edge the member drew
        assert_eq!(
            molt_engine::body_links(&w.doc(id).expect("open").raw),
            vec![molt_engine::BodyLink {
                target: "acme.md".to_string(),
                predicate: Some("works_at".to_string()),
            }]
        );

        // the display half is dropped where it only repeats the target -
        // ONE rule, the same the header form writes
        w.link_open("");
        w.set_link_target("acme.md");
        w.set_link_name("acme.md");
        w.link_toggle("is_a");
        assert!(w.link_commit());
        assert!(
            w.doc(id).expect("open").raw.ends_with("\n[[is_a::acme.md]]\n"),
            "{}",
            w.doc(id).expect("open").raw
        );
    }

    /// With the raw editor open the claim lands where the member is
    /// writing, keeping exactly one space on each side of it.
    #[test]
    fn an_inline_relation_lands_at_the_editors_cursor() {
        let at_offset = |at: usize| -> String {
            let mut w = Wiki::empty();
            w.set_base(
                &[
                    ("a.md".to_string(), Some("# A\n\nAnna works here.\n".to_string())),
                    ("acme.md".to_string(), Some("# Acme\n".to_string())),
                ],
                1,
            );
            let id = w.docs.first().expect("a.md").id;
            w.open(id);
            w.editing = true;
            w.set_cursor(at);
            w.link_open("");
            w.set_link_target("acme.md");
            w.link_toggle("works_at");
            assert!(w.link_commit(), "the write must land at {at}");
            w.doc(id).expect("open").raw.clone()
        };
        // between two words: one space either side, never two
        assert_eq!(
            at_offset(15),
            "# A\n\nAnna works [[works_at::acme.md|Acme]] here.\n"
        );
        // mid-word: the same rule, and it is where the member aimed
        assert_eq!(
            at_offset(7),
            "# A\n\nAn [[works_at::acme.md|Acme]] na works here.\n"
        );
        // at a line end the newline is already whitespace
        assert_eq!(
            at_offset(21),
            "# A\n\nAnna works here. [[works_at::acme.md|Acme]]\n"
        );
    }

    /// A caret this document did not produce must not decide where the
    /// claim lands: another tab's, one inside the front matter, one off a
    /// char boundary, one from a closed editor.
    #[test]
    fn a_stale_or_unusable_cursor_falls_back_to_the_end_of_the_body() {
        let write = |raw: &str, prepare: &dyn Fn(&mut Wiki, DocId)| -> String {
            let mut w = Wiki::empty();
            w.set_base(
                &[
                    ("a.md".to_string(), Some(raw.to_string())),
                    ("b.md".to_string(), Some("# B\n".to_string())),
                    ("acme.md".to_string(), Some("# Acme\n".to_string())),
                ],
                1,
            );
            let id = w.docs.first().expect("a.md").id;
            w.open(id);
            prepare(&mut w, id);
            w.link_open("");
            w.set_link_target("acme.md");
            w.link_toggle("is_a");
            assert!(w.link_commit());
            w.doc(id).expect("open").raw.clone()
        };
        let tail = "\n[[is_a::acme.md|Acme]]\n";

        // the editor is closed: there is no caret to speak of
        assert!(write("# A\n", &|w, _| w.set_cursor(2)).ends_with(tail));
        // the caret was measured in ANOTHER document
        assert!(write("# A\n", &|w, id| {
            let other = w.docs.iter().find(|d| d.path == "b.md").expect("b.md").id;
            w.open(other);
            w.editing = true;
            w.set_cursor(2);
            w.open(id);
        })
        .ends_with(tail));
        // inside the front matter, where a link would be a header edit
        assert!(write("---\ntype: person\n---\n# A\n", &|w, _| {
            w.editing = true;
            w.set_cursor(6);
        })
        .ends_with(tail));
        // off a char boundary
        assert!(write("# Ä\n", &|w, _| {
            w.editing = true;
            w.set_cursor(3);
        })
        .ends_with(tail));
    }

    /// Several relations are ONE insertion: a document can BE a thing and
    /// be PART of another at once, and one Undo takes the whole claim back.
    #[test]
    fn several_inline_relations_are_one_insertion_and_one_undo() {
        let mut w = Wiki::empty();
        w.set_base(
            &[
                ("a.md".to_string(), Some("# A\n".to_string())),
                ("acme.md".to_string(), Some("# Acme\n".to_string())),
            ],
            1,
        );
        let id = w.docs.first().expect("a.md").id;
        w.open(id);
        w.link_open("");
        w.set_link_target("acme.md");
        w.link_toggle("is_a");
        w.link_toggle("part_of");
        assert!(w.link_commit());
        assert_eq!(
            w.doc(id).expect("open").raw,
            "# A\n\n[[is_a::acme.md|Acme]] [[part_of::acme.md|Acme]]\n"
        );
        assert_eq!(
            molt_engine::body_links(&w.doc(id).expect("open").raw)
                .into_iter()
                .map(|l| (l.target, l.predicate))
                .collect::<Vec<_>>(),
            vec![
                ("acme.md".to_string(), Some("is_a".to_string())),
                ("acme.md".to_string(), Some("part_of".to_string())),
            ]
        );
        assert_eq!(w.stack_len(), 1);
        assert!(w.undo().is_ok());
        assert_eq!(w.doc(id).expect("open").raw, "# A\n");
    }

    /// The qualified relation has no inline shape, so the header stays
    /// reachable for it - and its write is parser-verified like every
    /// other header write here.
    #[test]
    fn the_qualified_form_lands_in_the_header_and_one_undo_takes_it_back() {
        let mut w = Wiki::empty();
        w.set_base(
            &[
                ("a.md".to_string(), Some("# A\n".to_string())),
                ("acme.md".to_string(), Some("# Acme\n".to_string())),
            ],
            1,
        );
        let id = w.docs.first().expect("a.md").id;
        w.open(id);
        w.link_open("");
        w.set_link_header(true);
        w.set_link_target("acme.md");
        w.link_toggle("works_at");
        w.set_link_qualifiers("since: 2019, role: CTO");
        assert!(w.link_commit());
        let raw = w.doc(id).expect("open").raw.clone();
        assert_eq!(
            molt_engine::properties(&raw).0.and_then(|m| m.get("works_at").cloned()),
            Some(serde_json::json!({
                "to": "[[acme.md|Acme]]",
                "since": 2019,
                "role": "CTO",
            })),
            "{raw}"
        );
        assert_eq!(w.stack_len(), 1);
        assert!(w.undo().is_ok());
        assert_eq!(w.doc(id).expect("open").raw, "# A\n");

        // …and without qualifiers the header write is the one that shipped
        w.link_open("");
        w.set_link_header(true);
        w.set_link_target("acme.md");
        w.link_toggle("works_at");
        assert!(w.link_commit());
        assert_eq!(
            w.doc(id).expect("open").raw,
            "---\nworks_at: \"[[acme.md|Acme]]\"\n---\n# A\n"
        );
    }

    /// A refusal leaves the document ALONE and says why: a key already
    /// holding a plain value is never silently converted, and a qualifier
    /// line outside the subset writes nothing.
    #[test]
    fn a_qualified_write_refuses_rather_than_converting() {
        let start = "---\nworks_at: \"[[x.md]]\"\n---\n# A\n";
        let mut w = Wiki::empty();
        w.set_base(
            &[
                ("a.md".to_string(), Some(start.to_string())),
                ("acme.md".to_string(), Some("# Acme\n".to_string())),
            ],
            1,
        );
        let id = w.docs.first().expect("a.md").id;
        w.open(id);
        let draft = |w: &mut Wiki, quals: &str| {
            w.link_open("");
            w.set_link_header(true);
            w.set_link_target("acme.md");
            w.link_toggle("works_at");
            w.set_link_qualifiers(quals);
        };

        draft(&mut w, "since: 2019");
        assert!(!w.link_commit());
        assert_eq!(w.link_error(), LINK_ERR_QUALIFIED);
        assert_eq!(w.doc(id).expect("open").raw, start, "nothing was written");

        // …a line the subset cannot read, a key it rejects, an empty
        // value, and the object key the write itself occupies
        for bad in ["since 2019", "1st: x", "since:", "to: x"] {
            draft(&mut w, bad);
            assert!(!w.link_commit(), "{bad} must not be written");
            assert_eq!(w.link_error(), LINK_ERR_QUAL_SYNTAX, "{bad}");
            assert_eq!(w.doc(id).expect("open").raw, start);
        }
        assert_eq!(w.stack_len(), 0, "a refusal is not a change");
    }

    /// An unclosed code fence masks everything after it, so the claim
    /// would assert nothing. Refuse and say so rather than write a link
    /// the index will never see.
    #[test]
    fn an_inline_write_that_would_assert_nothing_is_refused() {
        let start = "# A\n\n```\ncode\n";
        let mut w = Wiki::empty();
        w.set_base(
            &[
                ("a.md".to_string(), Some(start.to_string())),
                ("acme.md".to_string(), Some("# Acme\n".to_string())),
            ],
            1,
        );
        let id = w.docs.first().expect("a.md").id;
        w.open(id);
        w.link_open("");
        w.set_link_target("acme.md");
        w.link_toggle("is_a");
        assert!(!w.link_commit());
        assert_eq!(w.link_error(), LINK_ERR_BODY);
        assert_eq!(w.doc(id).expect("open").raw, start);
        assert_eq!(w.stack_len(), 0);
    }

    /// A header the parser rejects blocks the HEADER form only: an inline
    /// claim is prose and needs no header at all, so the modal's entry
    /// points must stay open on such a document.
    #[test]
    fn an_unreadable_header_does_not_block_the_inline_form() {
        let start = "---\nsee_also: [unclosed\n---\n# A\n";
        let mut w = Wiki::empty();
        w.set_base(
            &[
                ("a.md".to_string(), Some(start.to_string())),
                ("acme.md".to_string(), Some("# Acme\n".to_string())),
            ],
            1,
        );
        let id = w.docs.first().expect("a.md").id;
        w.open(id);
        assert!(!w.can_write_header());
        assert!(w.can_write_body());

        w.link_open("");
        w.set_link_target("acme.md");
        w.link_toggle("is_a");
        assert!(w.link_ready());
        assert!(w.link_commit());
        assert_eq!(
            w.doc(id).expect("open").raw,
            "---\nsee_also: [unclosed\n---\n# A\n\n[[is_a::acme.md|Acme]]\n",
            "the broken header stays exactly as the member wrote it"
        );
    }

    /// **Every header shape survives a relation write.** The line-wise
    /// edit keeps the member's style where it can read the shape; where
    /// it cannot, the PARSER catches it and a canonical re-emit takes
    /// over. What must never happen is a header the engine can no longer
    /// read - that costs the document all of its properties at once.
    #[test]
    fn a_relation_write_never_leaves_a_header_the_engine_cannot_read() {
        // (header body, the key to grow) - the shapes a member writes
        let shapes: &[(&str, &str)] = &[
            ("", "see_also"),
            ("tags: [x]\n", "see_also"),
            ("see_also: \"[[a.md]]\"\n", "see_also"),
            ("see_also: [\"[[a.md]]\"]\n", "see_also"),
            ("see_also: []\n", "see_also"),
            ("see_also:\n", "see_also"),
            // …the zero-indent block sequence, which is idiomatic YAML
            ("see_also:\n- \"[[a.md]]\"\n", "see_also"),
            ("see_also:\n    - \"[[a.md]]\"\n", "see_also"),
            // …a flow list continued on the next line
            ("see_also: [\"[[a.md]]\",\n  \"[[c.md]]\"]\n", "see_also"),
            // …the qualified relation's flat mapping
            ("authored_by:\n  to: \"[[a.md]]\"\n", "authored_by"),
            // …a block scalar, and a comment, and a space before the colon
            ("note: |\n  two\n  lines\n", "see_also"),
            ("tags: [x] # a note\n", "tags"),
            ("see_also : \"[[a.md]]\"\n", "see_also"),
            // …a key that is a number, and one that is not touched
            ("weight: 3\nsee_also: \"[[a.md]]\"\n", "see_also"),
        ];
        for (head, key) in shapes {
            let raw = format!("---\n{head}---\n# A\n");
            let before = molt_engine::properties(&raw)
                .0
                .unwrap_or_else(|| panic!("the fixture itself must parse: {raw:?}"));
            let next = with_relation(&raw, key, "[[b.md|B]]")
                .unwrap_or_else(|| panic!("refused a readable header: {raw:?}"));
            let after = molt_engine::properties(&next)
                .0
                .unwrap_or_else(|| panic!("wrote a header the engine rejects: {next:?}"));
            for (k, v) in &before {
                if k != key {
                    assert_eq!(after.get(k), Some(v), "{k} was lost writing {raw:?}");
                }
            }
            let mut want = molt_engine::header_value_list(before.get(*key));
            want.push(serde_json::Value::String("[[b.md|B]]".to_string()));
            assert_eq!(
                molt_engine::header_value_list(after.get(*key)),
                want,
                "the key must GROW, not be replaced: {raw:?} -> {next:?}"
            );
            assert!(next.ends_with("---\n# A\n"), "the body moved: {next:?}");
        }

        // a header the engine cannot read is not one this program edits
        for broken in [
            "---\nsee_also: [unclosed\n---\n# A\n",
            // a zero-indent flow continuation: yaml_rust2 rejects it, so
            // the document HAS no properties and we must not pretend
            "---\nsee_also: [\n  \"[[a.md]]\",\n]\n---\n# A\n",
        ] {
            assert!(molt_engine::properties(broken).0.is_none(), "the fixture is broken");
            assert_eq!(with_relation(broken, "see_also", "[[b.md]]"), None, "{broken:?}");
        }
    }

    /// A tag is whatever the member typed - the emitter quotes what would
    /// not survive a flow sequence instead of censoring it, and the
    /// parser confirms the write before it lands.
    #[test]
    fn a_tag_with_punctuation_still_writes_a_readable_header() {
        for tag in ["`draft`", "? x", "a, b", "\"q\"", "#tag", "a: b", "ümlaut", "x] y"] {
            let mut w = Wiki::empty();
            w.set_base(&[("a.md".to_string(), Some("# A\n".to_string()))], 1);
            let id = w.docs.first().expect("a.md").id;
            w.open(id);
            assert!(w.set_tags(id, &[tag.to_string()]), "{tag} was refused");
            let raw = &w.doc(id).expect("open").raw;
            let props = molt_engine::properties(raw)
                .0
                .unwrap_or_else(|| panic!("{tag} broke the header: {raw:?}"));
            assert_eq!(
                molt_engine::header_value_list(props.get(TAG_KEY)),
                vec![serde_json::Value::String(tag.to_string())],
                "{tag} did not come back as itself"
            );
        }
    }

    /// The offer leads with what the republic already says, and a
    /// relation the member added stays on the list when it is switched
    /// off again - otherwise the only way back is to retype it.
    #[test]
    fn the_relation_offer_holds_the_republics_own_keys_and_keeps_what_was_added() {
        let mut w = Wiki::empty();
        w.set_base(&[("a.md".to_string(), Some("# A\n".to_string()))], 1);
        let id = w.docs.first().expect("a.md").id;
        w.open(id);
        w.set_relation_vocab(vec!["lives_in".to_string(), "is_a".to_string()]);
        w.link_open("");

        let offer = w.link_relations();
        assert_eq!(offer.first().map(|(k, _)| k.as_str()), Some("lives_in"),
            "what the republic already uses comes first");
        assert_eq!(
            offer.iter().filter(|(k, _)| k == "is_a").count(),
            1,
            "a key the republic shares with the built-ins appears once"
        );
        assert!(offer.iter().any(|(k, _)| k == "part_of"), "the built-ins are still offered");

        w.set_link_custom("works_on");
        assert!(w.link_add_custom());
        assert!(w.link_relations().iter().any(|(k, on)| k == "works_on" && *on));
        w.link_toggle("works_on");
        assert!(
            w.link_relations().iter().any(|(k, on)| k == "works_on" && !*on),
            "switching it off must not take it off the list"
        );
    }

    /// A modal write is a DISCRETE change: one Undo takes it back and
    /// leaves the run of keystrokes that came before it alone.
    #[test]
    fn a_modal_write_is_its_own_undo_step() {
        let mut w = Wiki::empty();
        w.set_base(&[("a.md".to_string(), Some("# A\n".to_string()))], 1);
        let id = w.docs.first().expect("a.md").id;
        w.open(id);
        w.set_raw(id, "# A\n\ntyped\n");
        w.set_raw(id, "# A\n\ntyped more\n");
        assert_eq!(w.stack_len(), 1, "a run of keystrokes is one entry");

        w.link_open("");
        w.set_link_target("a.md");
        w.link_toggle("is_a");
        assert!(w.link_commit());
        assert_eq!(w.stack_len(), 2, "the modal write is its own entry");
        assert!(w.undo().is_ok(), "…and undoing it");
        assert_eq!(
            w.doc(id).expect("open").raw,
            "# A\n\ntyped more\n",
            "one Undo takes back the link, not the typing"
        );
    }

    /// The offer is absent while the ratified bytes are still on the wire:
    /// writing a header over a placeholder would edit a document this node
    /// has not read (the lazy base, §4.10).
    #[test]
    fn an_unfetched_document_gets_no_header_offer() {
        let mut w = Wiki::empty();
        w.set_base(&[("a.md".to_string(), None)], 1);
        let id = w.docs.first().expect("a.md").id;
        w.open(id);
        assert!(!w.can_add_tags());
        assert!(!w.set_tags(id, &["x".into()]));
        assert_eq!(w.doc(id).expect("open").status(), Status::Unchanged);

        w.load_base("a.md", "# A\n");
        assert!(w.can_add_tags());
    }

    /// A second header would be prose, not front matter - the offer has to
    /// disappear once the document has one.
    #[test]
    fn a_document_that_already_has_a_header_refuses_a_second() {
        let mut w = Wiki::empty();
        w.set_base(
            &[(
                "a.md".to_string(),
                Some("---\ntype: person\n---\n# A\n".to_string()),
            )],
            1,
        );
        let id = w.docs.first().expect("a.md").id;
        w.open(id);
        assert!(!w.can_add_tags());
        assert!(!w.set_tags(id, &["x".into()]));
        assert_eq!(
            w.doc(id).expect("open").raw,
            "---\ntype: person\n---\n# A\n"
        );
    }

    /// A header-only edit COLOURS. The prose diff cannot show it (the
    /// header is stripped from both sides), so the infobox carries the
    /// verdict instead - otherwise the changeset counter says "changed"
    /// while every panel says "identical".
    #[test]
    fn a_header_only_edit_colours_in_the_infobox() {
        let mut w = Wiki::empty();
        w.set_base(
            &[(
                "a.md".to_string(),
                Some("---\ntype: person\ntags: [one, two]\ncity: Berlin\n---\n# A\n".to_string()),
            )],
            1,
        );
        let id = w.docs.first().expect("a.md").id;
        w.open(id);
        assert!(
            w.infobox(id).iter().all(|r| r.status == 0),
            "an untouched document colours nothing"
        );

        // change one value, drop one, add one, and leave a list item alone
        w.set_raw(
            id,
            "---\ntype: place\ntags: [one]\nfounded: 1975\n---\n# A\n",
        );
        let rows = w.infobox(id);
        let row = |key: &str, i: usize| -> &InfoRow {
            let start = rows.iter().position(|r| r.key == key).expect("key present");
            &rows[start + i]
        };
        assert_eq!(row("type", 0).status, 2, "an edited value is changed");
        assert_eq!(row("type", 0).value, "place");
        assert_eq!(row("founded", 0).status, 1, "a new key is added");
        assert_eq!(row("city", 0).status, 3, "a dropped key is a ghost");
        assert_eq!(row("city", 0).value, "Berlin", "…showing what it was");
        assert_eq!(row("tags", 0).status, 0, "the surviving item is untouched");
        assert_eq!(row("tags", 1).status, 3, "…the dropped one is a ghost");

        // …and the prose still shows nothing, which is exactly why the
        // infobox has to
        assert!(
            w.preview(id).iter().all(|(_, st)| *st == BlockStatus::Same),
            "a header-only edit leaves the prose untouched"
        );
    }

    /// The readable `[[Name]]` form is a link in the preview AND resolves
    /// on click - the index already followed it, the pane did not.
    #[test]
    fn a_wiki_link_renders_and_opens() {
        let mut w = Wiki::empty();
        w.set_base(
            &[
                (
                    "start.md".to_string(),
                    Some("See [[Anna]] and [[Anna|her page]], `[[not a link]]`.\n".to_string()),
                ),
                ("Anna.md".to_string(), Some("# Anna\n".to_string())),
            ],
            1,
        );
        let start = w.docs.iter().find(|d| d.path == "start.md").expect("start").id;
        w.open(start);
        let blocks = w.preview(start);
        let spans: Vec<(String, String)> = blocks
            .iter()
            .flat_map(|(b, _)| b.spans.iter())
            .map(|s| (s.text.clone(), s.link.clone()))
            .collect();
        assert!(
            spans.contains(&("Anna".to_string(), "Anna".to_string())),
            "the bare form links: {spans:?}"
        );
        assert!(
            spans.contains(&("her page".to_string(), "Anna".to_string())),
            "the display half is shown, the target is the name: {spans:?}"
        );
        assert!(
            spans.iter().any(|(t, l)| t.contains("not a link") && l.is_empty()),
            "a code span is not navigation: {spans:?}"
        );

        // …and the click resolves a name that carries no extension
        assert!(w.open_link("Anna"), "a bare name opens its document");
        assert_eq!(w.active().expect("active").path, "Anna.md");
        assert!(!w.open_link("Nobody"), "a dead link stays put");
    }

    #[test]
    fn set_base_fills_updates_and_keeps_local_work() {
        let mut w = Wiki::empty();
        assert!(w.nav_rows().is_empty(), "an empty wiki starts with nothing");
        let base = vec![
            ("a.md".to_string(), Some("alpha\n".to_string())),
            ("dir/b.md".to_string(), Some("beta\n".to_string())),
        ];
        w.set_base(&base, 1);
        assert_eq!(w.base_rev, 1);
        let a = w.docs.iter().find(|d| d.path == "a.md").expect("a.md");
        assert_eq!(a.raw, "alpha\n");
        assert_eq!(a.status(), Status::Unchanged);
        let a_id = a.id;

        // local edit survives a base refresh of the OTHER file
        w.set_raw(a_id, "alpha local");
        let base2 = vec![
            ("a.md".to_string(), Some("alpha\n".to_string())),
            ("dir/b.md".to_string(), Some("beta v2\n".to_string())),
        ];
        w.set_base(&base2, 2);
        let a = w.docs.iter().find(|d| d.path == "a.md").expect("a.md");
        assert_eq!(a.id, a_id, "ids are stable across refreshes");
        assert_eq!(a.raw, "alpha local", "local work is kept");
        assert_eq!(a.status(), Status::Modified);
        let b = w.docs.iter().find(|d| d.path == "dir/b.md").expect("b");
        assert_eq!(b.raw, "beta v2\n", "an unedited doc follows the base");

        // the base moves UNDER the local edit: still kept, still Modified
        let base3 = vec![
            ("a.md".to_string(), Some("alpha v3\n".to_string())),
            ("dir/b.md".to_string(), Some("beta v2\n".to_string())),
        ];
        w.set_base(&base3, 3);
        let a = w.docs.iter().find(|d| d.path == "a.md").expect("a.md");
        assert_eq!(a.raw, "alpha local");
        assert_eq!(a.status(), Status::Modified);

        // a doc leaving the base: unedited vanishes (tab closed too),
        // edited stays as ADDED (your content is new against this base)
        w.open(a.id);
        let base4 = vec![("dir/b.md".to_string(), Some("beta v2\n".to_string()))];
        w.set_base(&base4, 4);
        let a = w.docs.iter().find(|d| d.path == "a.md").expect("edited stays");
        assert_eq!(a.status(), Status::Added);
        assert!(w.docs.iter().all(|d| d.path != "x.md"));
        let base5: Vec<(String, Option<String>)> = Vec::new();
        let b_id = w.docs.iter().find(|d| d.path == "dir/b.md").expect("b").id;
        w.open(b_id);
        w.set_base(&base5, 5);
        assert!(
            w.docs.iter().all(|d| d.path != "dir/b.md"),
            "an unedited doc leaves with its base"
        );
        assert!(
            w.tab_rows().iter().all(|t| t.label != "dir/b.md"),
            "…and its tab closes"
        );
    }

    // ---- the draft survives a restart (shared_memory_real.md WP-D) ---------

    /// Local work round-trips through the serialized draft — edits, the
    /// undo stack, open tabs; a clean tree serializes to "" (the stored
    /// file is then removed); the rebase after restore reconciles a base
    /// that moved while the app was closed.
    #[test]
    fn a_draft_round_trips_and_a_clean_tree_is_empty() {
        let mut w = Wiki::empty();
        let base = vec![("a.md".to_string(), Some("alpha\n".to_string()))];
        w.set_base(&base, 1);
        assert_eq!(w.to_draft(), "", "clean + no tabs = nothing to store");
        let a_id = w.docs.iter().find(|d| d.path == "a.md").expect("a").id;
        w.open(a_id);
        w.set_raw(a_id, "alpha local");
        let draft = w.to_draft();
        assert!(!draft.is_empty());

        let mut w2 = Wiki::empty();
        assert!(w2.restore_draft(&draft));
        w2.set_base(&base, 1);
        let a = w2.docs.iter().find(|d| d.path == "a.md").expect("a");
        assert_eq!(a.raw, "alpha local");
        assert_eq!(a.status(), Status::Modified);
        assert_eq!(w2.tab_rows().len(), 1, "the open tab survives");
        assert!(!w2.stack_rows().is_empty(), "the undo stack survives");
        // …and a base that moved while closed reconciles like a live move
        let base2 = vec![("a.md".to_string(), Some("alpha v2\n".to_string()))];
        let mut w3 = Wiki::empty();
        assert!(w3.restore_draft(&draft));
        w3.set_base(&base2, 2);
        let a = w3.docs.iter().find(|d| d.path == "a.md").expect("a");
        assert_eq!(a.raw, "alpha local", "local work is kept");
        assert!(!w3.restore_draft(""), "an empty draft is a no-op");
    }

    // ---- the rescue (shared_memory_real.md §4: declined/superseded) --------

    /// A declined or superseded proposal's patch comes back as LOCAL
    /// drafts: best-effort per file against the CURRENT working copy,
    /// with real stack entries (the changeset panel must show and the
    /// next vote must carry the rescued work); what no longer fits is
    /// skipped and counted honestly.
    #[test]
    fn rescue_restores_what_fits_and_reports_what_does_not() {
        let mut w = Wiki::empty();
        w.set_base(
            &[("a.md".to_string(), Some("hello\nworld\n".to_string()))],
            1,
        );
        // the patch: edits a.md AND adds new.md AND edits a file that is
        // gone from this base
        let patch = "diff --git a/a.md b/a.md\n--- a/a.md\n+++ b/a.md\n@@ -1,2 +1,2 @@\n hello\n-world\n+welt\n\
diff --git a/new.md b/new.md\nnew file mode 100644\n--- /dev/null\n+++ b/new.md\n@@ -0,0 +1,1 @@\n+fresh\n\
diff --git a/gone.md b/gone.md\n--- a/gone.md\n+++ b/gone.md\n@@ -1,1 +1,1 @@\n-x\n+y\n";
        let (applied, skipped) = w.rescue_patch(patch);
        assert_eq!((applied, skipped), (2, 1));
        let a = w.docs.iter().find(|d| d.path == "a.md").expect("a.md");
        assert_eq!(a.raw, "hello\nwelt\n");
        assert_eq!(a.status(), Status::Modified);
        let n = w.docs.iter().find(|d| d.path == "new.md").expect("new.md");
        assert_eq!(n.raw, "fresh\n");
        assert_eq!(n.status(), Status::Added);
        assert!(
            !w.stack_rows().is_empty(),
            "the rescue records stack entries - the panel must show"
        );
        // …and the rescued changeset votes: the built patch folds cleanly
        let built = w.build_patch().expect("patch");
        let mut tree = std::collections::BTreeMap::from([(
            "a.md".to_string(),
            "hello\nworld\n".to_string(),
        )]);
        molt_core::wiki_fold::apply_patch(
            &mut tree,
            &molt_core::wiki_fold::parse_patch(&built),
        )
        .expect("the rescued changeset applies");
        // a rescue onto DIRTY local work never overwrites it
        let a_id = w.docs.iter().find(|d| d.path == "a.md").expect("a").id;
        w.set_raw(a_id, "my own words");
        let (applied2, skipped2) = w.rescue_patch(patch);
        assert_eq!(applied2, 0, "nothing fits a diverged working copy");
        assert_eq!(skipped2, 3);
        let a = w.docs.iter().find(|d| d.path == "a.md").expect("a.md");
        assert_eq!(a.raw, "my own words", "local work is never clobbered");
    }

    // ---- the fold round-trip (shared_memory_real.md WP-A keystone) ---------

    /// THE contract between the proposer and every folder: the net patch
    /// `build_patch` emits, applied strictly by `molt_core::wiki_fold`
    /// onto the BASE tree, reproduces the proposer's working docs
    /// byte-exactly — add, edit, rename and delete included. If this
    /// breaks, members would ratify one content and fold another.
    #[test]
    fn a_built_patch_folds_byte_exactly_onto_the_base_tree() {
        let mut w = Wiki::sample();
        let base_tree: std::collections::BTreeMap<String, String> = w
            .docs
            .iter()
            .filter_map(|d| d.base.as_ref().and_then(|b| b.raw.clone().map(|r| (b.path.clone(), r))))
            .collect();
        let id_of = |w: &Wiki, name: &str| {
            w.docs
                .iter()
                .find(|d| d.name() == name)
                .map(|d| d.id)
                .expect("doc")
        };
        // one of each kind: edit, rename+edit, delete, new file
        let glossary = id_of(&w, "glossary.md");
        w.set_raw(glossary, "# Words\n\nnew and short.");
        let relay = id_of(&w, "2026-06-14-relay.md");
        w.rename_commit(relay, "relay-decision").expect("rename");
        w.set_raw(relay, "# Relay\n\nmoved and edited");
        let charter = id_of(&w, "charter.md");
        w.delete(charter);
        let draft = w.new_file();
        w.rename_commit(draft, "todo").expect("rename");
        w.set_raw(draft, "# Todo\n\n- first\n- second");

        let patch = w.build_patch().expect("patch");
        let mut tree = base_tree;
        molt_core::wiki_fold::apply_patch(&mut tree, &molt_core::wiki_fold::parse_patch(&patch))
            .expect("the built patch applies strictly");

        let want: std::collections::BTreeMap<String, String> = w
            .docs
            .iter()
            .filter(|d| d.status() != Status::Deleted)
            .map(|d| (d.path.clone(), d.raw.clone()))
            .collect();
        assert_eq!(tree, want, "fold(base, build_patch) == working docs");
    }

    /// A document whose ratified bytes were dropped while it carried an
    /// edit must not become a patch: the base is not here, so a diff
    /// against nothing would propose deleting what the members ratified.
    #[test]
    fn an_edit_over_dropped_base_bytes_is_not_a_patch() {
        let mut w = Wiki::empty();
        w.set_base(&[("a.md".to_string(), Some("ratified\n".to_string()))], 1);
        let id = w.docs.first().expect("a.md").id;
        w.set_raw(id, "my own words\n");
        // the base moved and this document's bytes came back unheld
        w.set_base(&[("a.md".to_string(), None)], 2);
        assert_eq!(w.build_patch(), None, "no patch over bytes we do not hold");
    }

    // ---- in-preview links --------------------------------------------------

    #[test]
    fn blocks_carry_link_spans_for_md_targets_only() {
        let blocks = parse_blocks("Read [charter](charter.md) and [web](https://x.example) now.");
        assert_eq!(blocks.len(), 1);
        // flat text stays what it was — the diff layer keys on it
        assert_eq!(blocks[0].text, "Read charter and web now.");
        let spans: Vec<(&str, &str)> = blocks[0]
            .spans
            .iter()
            .map(|s| (s.text.as_str(), s.link.as_str()))
            .collect();
        assert_eq!(
            spans,
            vec![
                ("Read ", ""),
                ("charter", "charter.md"),
                (" and web now.", ""),
            ]
        );
    }

    /// The inline predicate reaches the span, and only the span: the text
    /// a reader sees is the display half (else the name), never
    /// `pred::Name`. The split is the index's, so a link the graph reads
    /// as typed cannot render as prose here.
    #[test]
    fn a_typed_link_shows_its_target_and_carries_its_predicate() {
        let blocks = parse_blocks(
            "She [[works_at::Acme|Acme GmbH]] and [[knows::Bea]] and [[Carl]], \
             but `[[works_at::Beta]]` is an example and [[1bad::Delta]] is a name.",
        );
        assert_eq!(blocks.len(), 1);
        let spans: Vec<(&str, &str, &str)> = blocks[0]
            .spans
            .iter()
            .map(|s| (s.text.as_str(), s.link.as_str(), s.rel.as_str()))
            .collect();
        assert_eq!(
            spans,
            vec![
                ("She ", "", ""),
                ("Acme GmbH", "Acme", "works_at"),
                (" and ", "", ""),
                ("Bea", "Bea", "knows"),
                (" and ", "", ""),
                ("Carl", "Carl", ""),
                (", but [[works_at::Beta]] is an example and ", "", ""),
                ("1bad::Delta", "1bad::Delta", ""),
                (" is a name.", "", ""),
            ]
        );
    }

    #[test]
    fn a_plain_block_is_one_plain_span() {
        let blocks = parse_blocks("No links here, `just code`.");
        assert_eq!(blocks.len(), 1);
        let spans = &blocks[0].spans;
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].text, blocks[0].text);
        assert_eq!(spans[0].link, "");
    }

    #[test]
    fn open_link_resolves_exact_path_then_unique_basename() {
        let mut w = Wiki::sample();
        assert!(w.open_link("glossary.md"));
        assert_eq!(w.active().expect("open").path, "glossary.md");
        assert!(w.open_link("runbooks/node-recovery.md"));
        assert_eq!(w.active().expect("open").path, "runbooks/node-recovery.md");
        // a hand-written link often skips the folder — the unique basename
        assert!(w.open_link("node-recovery.md"));
        assert_eq!(w.active().expect("open").path, "runbooks/node-recovery.md");
        // a miss changes nothing
        let before = w.active_id();
        assert!(!w.open_link("missing.md"));
        assert_eq!(w.active_id(), before);
    }

    #[test]
    fn open_link_skips_deleted_docs() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        w.delete(glossary);
        assert!(!w.open_link("glossary.md"));
    }

    // ---- drag-move (item 7) -----------------------------------------------

    #[test]
    fn a_drop_resolves_folder_file_and_past_end_targets() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        // row 0 is the "decisions" folder → into it
        w.drop_on_row(glossary, 0).expect("drop on folder");
        assert_eq!(w.doc(glossary).expect("doc").path, "decisions/glossary.md");
        // a file row in guides → next to that file
        let guides_row = w
            .nav_rows()
            .iter()
            .position(|r| r.label == "onboarding-guide.md")
            .expect("row");
        w.drop_on_row(glossary, guides_row).expect("drop on file");
        assert_eq!(w.doc(glossary).expect("doc").path, "guides/glossary.md");
        // past the list end → root
        w.drop_on_row(glossary, 999).expect("drop past end");
        assert_eq!(w.doc(glossary).expect("doc").path, "glossary.md");
    }

    // ---- the changeset stack (panel, undo, reverts) ------------------------

    #[test]
    fn keystrokes_coalesce_into_one_stack_entry_per_edit_run() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        let charter = id_of(&w, "charter.md");
        let base = w.doc(glossary).expect("doc").raw.clone();
        // echoing the current buffer back is not a change
        w.set_raw(glossary, &base);
        assert_eq!(w.stack_len(), 0);
        w.set_raw(glossary, &format!("{base}x"));
        w.set_raw(glossary, &format!("{base}xy"));
        assert_eq!(w.stack_len(), 1, "one run of keystrokes, one entry");
        w.set_raw(charter, "# Charter\n\nshorter.");
        assert_eq!(w.stack_len(), 2);
        // returning to the same doc starts a NEW run
        w.set_raw(glossary, &format!("{base}xyz"));
        assert_eq!(w.stack_len(), 3);
        // undo of that run lands on the state BEFORE it, not on base
        w.undo().expect("undo");
        assert_eq!(w.doc(glossary).expect("doc").raw, format!("{base}xy"));
    }

    #[test]
    fn undo_walks_the_stack_in_lifo_order() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        let relay = id_of(&w, "2026-06-14-relay.md");
        let charter = id_of(&w, "charter.md");
        let base = w.doc(glossary).expect("doc").raw.clone();
        w.set_raw(glossary, &format!("{base}\n\nMore."));
        w.rename_commit(relay, "relay-decision").expect("rename");
        w.delete(charter);
        assert_eq!(w.stack_len(), 3);
        w.undo().expect("undo delete");
        assert_eq!(w.doc(charter).expect("doc").status(), Status::Unchanged);
        w.undo().expect("undo rename");
        assert_eq!(w.doc(relay).expect("doc").path, "decisions/2026-06-14-relay.md");
        w.undo().expect("undo edit");
        assert_eq!(w.doc(glossary).expect("doc").status(), Status::Unchanged);
        assert_eq!(w.stack_len(), 0);
    }

    #[test]
    fn undo_brings_a_deleted_draft_back_and_a_second_undo_removes_it() {
        let mut w = Wiki::sample();
        let id = w.new_file();
        assert_eq!(w.stack_len(), 1);
        w.delete(id); // an added doc vanishes from the tree …
        assert!(w.nav_rows().iter().all(|r| r.id != id));
        assert_eq!(w.stack_len(), 2, "… but the action is on the stack");
        w.undo().expect("undo the delete");
        let row = w
            .nav_rows()
            .into_iter()
            .find(|r| r.id == id)
            .expect("draft is back");
        assert_eq!(row.status, Status::Added);
        w.undo().expect("undo the create");
        assert!(w.nav_rows().iter().all(|r| r.id != id));
        assert_eq!(w.stack_len(), 0);
        assert!(w.tab_rows().iter().all(|t| t.id != id));
    }

    #[test]
    fn revert_all_restores_the_base_snapshot_and_empties_the_stack() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        let charter = id_of(&w, "charter.md");
        w.set_raw(glossary, "# Glossary\n\ngutted.");
        w.delete(charter);
        let draft = w.new_file();
        w.new_folder();
        w.move_to(glossary, Some("decisions")).expect("move");
        assert!(w.stack_len() > 0);
        w.revert_all();
        assert_eq!(w.stack_len(), 0);
        assert_eq!(w.change_counts(), (0, 0, 0));
        assert_eq!(w.changeset_counts(), ChangesetCounts::default());
        assert!(w.nav_rows().iter().all(|r| r.id != draft));
        assert!(w.folders_named().iter().all(|f| f != "new-folder-1"));
        assert_eq!(w.doc(glossary).expect("doc").path, "glossary.md");
        assert_eq!(w.doc(charter).expect("doc").status(), Status::Unchanged);
    }

    #[test]
    fn revert_doc_restores_one_file_and_drops_only_its_entries() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        let charter = id_of(&w, "charter.md");
        w.set_raw(glossary, "# Glossary\n\ngutted.");
        w.rename_commit(glossary, "words").expect("rename");
        w.set_raw(charter, "# Charter\n\nshorter.");
        assert_eq!(w.stack_len(), 3);
        w.revert_doc(glossary).expect("revert");
        assert_eq!(w.doc(glossary).expect("doc").status(), Status::Unchanged);
        assert_eq!(w.doc(glossary).expect("doc").path, "glossary.md");
        assert_eq!(w.stack_len(), 1, "the charter edit survives");
        // a pending deletion is revertable the same way
        w.delete(charter);
        w.revert_doc(charter).expect("revert deletion");
        assert_eq!(w.doc(charter).expect("doc").status(), Status::Unchanged);
        assert_eq!(w.stack_len(), 0);
    }

    #[test]
    fn revert_doc_refuses_when_the_base_path_is_taken() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        w.rename_commit(glossary, "words").expect("rename away");
        let draft = w.new_file();
        w.rename_commit(draft, "glossary").expect("squat the base name");
        assert!(w.revert_doc(glossary).is_err());
        assert_eq!(w.doc(glossary).expect("doc").path, "words.md");
        assert_eq!(w.stack_len(), 3, "nothing was dropped");
    }

    #[test]
    fn undo_refuses_when_the_inverse_path_is_taken() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        w.rename_commit(glossary, "words").expect("rename away");
        let draft = w.new_file();
        w.rename_commit(draft, "glossary").expect("squat the base name");
        w.delete(draft); // draft (at glossary.md) leaves, snapshot on stack
        w.revert_doc(glossary).expect("glossary back at its base path");
        // undoing the draft's deletion would reinsert it at glossary.md,
        // which glossary holds again — refused, stack intact
        let before = w.stack_len();
        assert!(w.undo().is_err());
        assert_eq!(w.stack_len(), before);
    }

    #[test]
    fn stack_rows_narrate_the_actions_with_record_time_labels() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        w.set_raw(glossary, "# Glossary\n\ngutted.");
        let id = w.new_file();
        w.rename_commit(id, "notes").expect("rename");
        w.move_to(glossary, Some("decisions")).expect("move");
        w.new_folder();
        let treasury = id_of(&w, "2026-07-02-treasury.md");
        w.delete(treasury);
        let rows = w.stack_rows();
        let got: Vec<(ChangeKind, String)> =
            rows.into_iter().map(|r| (r.kind, r.label)).collect();
        assert_eq!(
            got,
            vec![
                (ChangeKind::Edited, "glossary.md".to_string()),
                (ChangeKind::Created, "untitled-1.md".to_string()),
                (ChangeKind::Renamed, "untitled-1.md → notes.md".to_string()),
                (ChangeKind::Moved, "glossary.md → decisions/".to_string()),
                (ChangeKind::CreatedFolder, "new-folder-1/".to_string()),
                (ChangeKind::Deleted, "2026-07-02-treasury.md".to_string()),
            ]
        );
    }

    // ---- the changeset summary + the git patch -----------------------------

    #[test]
    fn changeset_counts_split_new_deleted_moved_and_touched_lines() {
        let mut w = Wiki::sample();
        let treasury = id_of(&w, "2026-07-02-treasury.md");
        let glossary = id_of(&w, "glossary.md");
        let onboarding = id_of(&w, "onboarding-guide.md");
        w.new_file();
        w.delete(treasury);
        w.move_to(glossary, Some("decisions")).expect("move");
        let base = w.doc(onboarding).expect("doc").raw.clone();
        w.set_raw(
            onboarding,
            &base.replace(
                "- Work through the MLS & SMP reading list, messaging layer first.",
                "- Work through the reading list.",
            ),
        );
        assert_eq!(
            w.changeset_counts(),
            ChangesetCounts { added: 1, deleted: 1, moved: 1, lines: 1 }
        );
    }

    #[test]
    fn the_patch_covers_add_edit_rename_and_delete_sorted_by_path() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        let relay = id_of(&w, "2026-06-14-relay.md");
        let charter = id_of(&w, "charter.md");
        let base = w.doc(glossary).expect("doc").raw.clone();
        w.set_raw(
            glossary,
            &base.replace(
                "- Seal - the moment a proposal reaches the threshold and becomes canon.",
                "- Seal - the m-of-n moment.",
            ),
        );
        w.rename_commit(relay, "relay-decision").expect("pure rename");
        w.delete(charter);
        let draft = w.new_file();
        w.rename_commit(draft, "todo").expect("rename");
        w.set_raw(draft, "# Todo\n\n- first");
        let patch = w.build_patch().expect("patch");
        // edited file: plain hunks
        assert!(patch.contains("diff --git a/glossary.md b/glossary.md"));
        assert!(patch.contains("+- Seal - the m-of-n moment."));
        // pure rename: headers only, no hunks against the old path
        assert!(patch.contains(
            "diff --git a/decisions/2026-06-14-relay.md b/decisions/relay-decision.md"
        ));
        assert!(patch.contains("similarity index 100%"));
        assert!(patch.contains("rename from decisions/2026-06-14-relay.md"));
        assert!(patch.contains("rename to decisions/relay-decision.md"));
        assert!(!patch.contains("--- a/decisions/2026-06-14-relay.md"));
        // deletion
        assert!(patch.contains("deleted file mode 100644"));
        assert!(patch.contains("--- a/charter.md"));
        assert!(patch.contains("+++ /dev/null"));
        assert!(patch.contains("-# Charter"));
        // addition
        assert!(patch.contains("new file mode 100644"));
        assert!(patch.contains("--- /dev/null"));
        assert!(patch.contains("+++ b/todo.md"));
        assert!(patch.contains("@@ -0,0 +1,3 @@"));
        assert!(patch.contains("+# Todo"));
        // deterministic order: sorted by display path
        let order: Vec<usize> = [
            "diff --git a/charter.md",
            "diff --git a/decisions/2026-06-14-relay.md",
            "diff --git a/glossary.md",
            "diff --git a/todo.md",
        ]
        .iter()
        .map(|n| patch.find(n).expect("present"))
        .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "sorted: {order:?}");
    }

    #[test]
    fn a_rename_with_edits_carries_its_hunks_under_the_rename_header() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        w.rename_commit(glossary, "words").expect("rename");
        w.set_raw(glossary, "# Words\n\nshort now.");
        let patch = w.build_patch().expect("patch");
        assert!(patch.contains("diff --git a/glossary.md b/words.md"));
        assert!(patch.contains("rename from glossary.md"));
        assert!(patch.contains("rename to words.md"));
        assert!(patch.contains("--- a/glossary.md"));
        assert!(patch.contains("+++ b/words.md"));
        assert!(!patch.contains("similarity index"));
    }

    #[test]
    fn a_changeset_that_nets_out_builds_no_patch() {
        let mut w = Wiki::sample();
        assert!(w.build_patch().is_none(), "clean tree, no patch");
        let glossary = id_of(&w, "glossary.md");
        let base = w.doc(glossary).expect("doc").raw.clone();
        w.set_raw(glossary, &format!("{base}\n\nMore."));
        w.set_raw(glossary, &base);
        assert!(w.stack_len() > 0, "the actions happened");
        assert!(w.build_patch().is_none(), "… but nothing net-changed");
        // an added empty folder is not patch content either
        w.new_folder();
        assert!(w.build_patch().is_none());
    }

    // ---- link markup (copy link) -------------------------------------------

    #[test]
    fn link_markup_names_the_file_and_keeps_the_full_path() {
        let w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        let recovery = id_of(&w, "node-recovery.md");
        assert_eq!(
            w.link_markup(glossary).expect("markup"),
            "[glossary](glossary.md)"
        );
        assert_eq!(
            w.link_markup(recovery).expect("markup"),
            "[node-recovery](runbooks/node-recovery.md)"
        );
        assert!(w.link_markup(9999).is_none());
    }

    // ---- reveal (🎯) -------------------------------------------------------

    #[test]
    fn reveal_marks_the_active_tab_and_unfolds_its_folder() {
        let mut w = Wiki::sample();
        let recovery = id_of(&w, "node-recovery.md");
        w.open(recovery);
        w.set_all_folders(false);
        let charter = id_of(&w, "charter.md");
        w.mark(charter); // mark diverges from active
        w.reveal();
        assert_eq!(w.marked(), Some(recovery));
        assert!(
            w.nav_rows().iter().any(|r| r.id == recovery),
            "the folder unfolded so the row is visible"
        );
    }

    #[test]
    fn reveal_says_where_the_row_is() {
        let mut w = Wiki::sample();
        let recovery = id_of(&w, "node-recovery.md");
        w.open(recovery);
        w.set_all_folders(false);
        let at = w.reveal().expect("a row index");
        let rows = w.nav_rows();
        assert_eq!(rows[at].id, recovery, "the index names the marked row");
        assert!(at > 0, "runbooks/ sorts after decisions/ and guides/");
        // nothing active: nothing to reveal
        assert!(Wiki::empty().reveal().is_none());
    }

    #[test]
    fn base_folders_start_closed_and_a_new_folder_starts_open() {
        let mut w = Wiki::empty();
        w.set_base(
            &[
                ("a/x.md".to_string(), Some("# x".to_string())),
                ("a/b/y.md".to_string(), Some("# y".to_string())),
                ("top.md".to_string(), Some("# top".to_string())),
            ],
            1,
        );
        let rows = w.nav_rows();
        assert_eq!(
            rows.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(),
            vec!["a", "top.md"],
            "closed: the folder row and the root file, nothing under a/"
        );
        assert!(rows.iter().all(|r| !r.open));
        // a base that moves keeps the member's fold state
        w.toggle_folder("a");
        w.set_base(
            &[
                ("a/x.md".to_string(), Some("# x".to_string())),
                ("a/b/y.md".to_string(), Some("# y".to_string())),
                ("a/c/z.md".to_string(), Some("# z".to_string())),
            ],
            2,
        );
        let rows = w.nav_rows();
        assert!(rows.iter().any(|r| r.label == "a" && r.open), "a/ stays open");
        assert!(rows.iter().any(|r| r.label == "c" && !r.open), "the new a/c/ arrives closed");
        // a folder the member creates is where they work: open
        let name = w.new_folder();
        assert!(w.nav_rows().iter().any(|r| r.label == name && r.open));
    }

    // ---- folder verbs (rename / move / delete / new-file-in) --------------

    /// The 2026-08-15 live-crash sequence, pinned at the model level:
    /// empty wiki → new folder → new file beside it → drag it in.
    #[test]
    fn the_crash_sequence_folder_then_file_then_drop_nests_the_file() {
        let mut w = Wiki::empty();
        let folder = w.new_folder();
        w.rename_cancel();
        let id = w.new_file();
        w.rename_cancel();
        // row 0 is the folder (folders sort before root files)
        w.drop_on_row(id, 0).expect("drop into the folder");
        let d = w.nav_rows();
        assert_eq!(d[0].label, folder);
        assert_eq!(d[1].depth, 1, "the file row nests under the folder");
    }

    #[test]
    fn a_new_folder_starts_in_rename_mode() {
        let mut w = Wiki::empty();
        let name = w.new_folder();
        assert_eq!(w.renaming_folder(), Some(name.as_str()));
        assert!(
            w.nav_rows()[0].renaming,
            "the folder row renders the rename input"
        );
        w.rename_cancel();
        assert_eq!(w.renaming_folder(), None);
    }

    #[test]
    fn renaming_a_folder_rewrites_its_files_and_undo_restores() {
        let mut w = Wiki::sample();
        w.rename_folder_commit("decisions", "archive")
            .expect("rename");
        assert!(w.folders_named().contains(&"archive".to_string()));
        assert!(!w.folders_named().contains(&"decisions".to_string()));
        let relay = id_of(&w, "2026-06-14-relay.md");
        assert!(w
            .nav_rows()
            .iter()
            .any(|r| r.id == relay && r.status == Status::Modified));
        let rows = w.stack_rows();
        assert_eq!(rows.last().expect("entry").kind, ChangeKind::Renamed);
        w.undo().expect("undo");
        assert!(w.folders_named().contains(&"decisions".to_string()));
        assert!(w
            .nav_rows()
            .iter()
            .any(|r| r.id == relay && r.status == Status::Unchanged));
    }

    #[test]
    fn folder_rename_refuses_collisions_and_bad_names() {
        let mut w = Wiki::sample();
        assert!(w.rename_folder_commit("decisions", "runbooks").is_err());
        assert!(w.rename_folder_commit("decisions", "").is_err());
        assert!(w.rename_folder_commit("decisions", "a/b").is_err());
        // renaming to itself is a silent no-op
        w.rename_folder_commit("decisions", "decisions")
            .expect("no-op");
        assert_eq!(w.stack_len(), 0);
    }

    #[test]
    fn a_folder_move_with_a_name_collision_changes_nothing() {
        let mut w = Wiki::sample();
        // plant decisions/runbooks so the drag target is taken
        w.new_folder_in("decisions").expect("subfolder");
        w.rename_folder_commit("decisions/new-folder-1", "runbooks")
            .expect("rename");
        let before: Vec<String> = w.nav_rows().iter().map(|r| r.label.clone()).collect();
        assert!(w.drop_folder_on_row("runbooks", 0).is_err());
        let after: Vec<String> = w.nav_rows().iter().map(|r| r.label.clone()).collect();
        assert_eq!(before, after, "all-or-nothing: nothing moved");
    }

    #[test]
    fn deleting_an_added_folder_removes_it_and_undo_brings_it_back() {
        let mut w = Wiki::empty();
        let folder = w.new_folder();
        w.rename_cancel();
        let id = w.new_file();
        w.rename_cancel();
        w.drop_on_row(id, 0).expect("into folder");
        w.delete_folder(&folder);
        assert!(w.nav_rows().is_empty(), "folder and draft file both gone");
        w.undo().expect("undo folder");
        w.undo().expect("undo file");
        assert_eq!(w.nav_rows().len(), 2, "folder row and file row are back");
    }

    #[test]
    fn deleting_a_base_folder_keeps_struck_rows_under_it() {
        let mut w = Wiki::sample();
        w.delete_folder("runbooks");
        assert!(w.folders_named().contains(&"runbooks".to_string()));
        let recovery = id_of(&w, "node-recovery.md");
        assert!(w
            .nav_rows()
            .iter()
            .any(|r| r.id == recovery && r.status == Status::Deleted));
    }

    #[test]
    fn new_file_in_creates_inside_the_folder() {
        let mut w = Wiki::sample();
        let id = w.new_file_in("runbooks");
        w.rename_cancel();
        let rows = w.nav_rows();
        let row = rows.iter().find(|r| r.id == id).expect("new row");
        assert_eq!(row.depth, 1, "created inside the folder");
    }

    #[test]
    fn revert_all_restores_base_folder_names_after_a_folder_rename() {
        let mut w = Wiki::sample();
        w.rename_folder_commit("decisions", "archive")
            .expect("rename");
        w.revert_all();
        assert!(w.folders_named().contains(&"decisions".to_string()));
        assert!(!w.folders_named().contains(&"archive".to_string()));
    }

    // ---- nested folders (2026-08-15: folders move INTO folders) -----------

    /// Two nested folders with a file each: the navigator recurses in
    /// order, with depth per row, and a closed parent hides the subtree.
    #[test]
    fn nested_nav_rows_carry_depth_and_fold_whole_subtrees() {
        let mut w = Wiki::empty();
        w.new_folder();
        w.rename_folder_commit("new-folder-1", "a").expect("rename");
        let sub = w.new_folder_in("a").expect("subfolder");
        assert_eq!(sub, "a/new-folder-1");
        w.rename_folder_commit("a/new-folder-1", "b").expect("rename");
        let id = w.new_file_in("a/b");
        w.rename_cancel();
        let rows = w.nav_rows();
        let labels: Vec<(String, usize)> =
            rows.iter().map(|r| (r.label.clone(), r.depth)).collect();
        assert_eq!(
            labels,
            vec![
                ("a".to_string(), 0),
                ("b".to_string(), 1),
                ("untitled-1.md".to_string(), 2),
            ]
        );
        // folder rows carry their full path as identity
        assert_eq!(rows[1].path, "a/b");
        assert_eq!(rows.iter().find(|r| r.id == id).map(|r| r.depth), Some(2));
        // closing the ROOT folder hides the whole subtree
        w.toggle_folder("a");
        assert_eq!(w.nav_rows().len(), 1);
    }

    /// Dragging a folder onto another folder moves it UNDER it — subtree
    /// (files and child folders) travels along; onto itself/descendant
    /// refuses.
    #[test]
    fn a_folder_drag_moves_it_under_the_target_with_its_subtree() {
        let mut w = Wiki::sample();
        // runbooks (row index of the decisions folder row is 0)
        w.drop_folder_on_row("runbooks", 0).expect("move under");
        assert!(w.folders_named().contains(&"decisions/runbooks".to_string()));
        assert!(!w.folders_named().contains(&"runbooks".to_string()));
        let recovery = id_of(&w, "node-recovery.md");
        let rows = w.nav_rows();
        let row = rows.iter().find(|r| r.id == recovery).expect("moved file");
        assert_eq!(row.depth, 2);
        // cycles refuse: "decisions" cannot move under its own child
        let sub_row = rows
            .iter()
            .position(|r| r.path == "decisions/runbooks")
            .expect("subfolder row");
        assert!(w.drop_folder_on_row("decisions", sub_row).is_err());
        // undo restores the top-level shape
        w.undo().expect("undo");
        assert!(w.folders_named().contains(&"runbooks".to_string()));
        assert_eq!(w.change_counts(), (0, 0, 0));
    }

    /// A nested folder moves back to the root via the explicit verb.
    #[test]
    fn a_nested_folder_moves_to_root() {
        let mut w = Wiki::sample();
        w.drop_folder_on_row("runbooks", 0).expect("move under");
        w.move_folder_to_root("decisions/runbooks").expect("to root");
        assert!(w.folders_named().contains(&"runbooks".to_string()));
        let recovery = id_of(&w, "node-recovery.md");
        let rows = w.nav_rows();
        assert_eq!(
            rows.iter().find(|r| r.id == recovery).map(|r| r.depth),
            Some(1)
        );
    }

    /// Renaming a folder with a subtree rewrites child folder entries and
    /// every doc path under it.
    #[test]
    fn renaming_a_parent_folder_rewrites_the_subtree() {
        let mut w = Wiki::sample();
        w.drop_folder_on_row("runbooks", 0).expect("move under");
        w.rename_folder_commit("decisions", "archive").expect("rename");
        assert!(w.folders_named().contains(&"archive/runbooks".to_string()));
        let recovery = id_of(&w, "node-recovery.md");
        let rows = w.nav_rows();
        assert!(rows.iter().any(|r| r.id == recovery), "file still visible");
        w.undo().expect("undo rename");
        assert!(w.folders_named().contains(&"decisions/runbooks".to_string()));
    }

    /// A file dropped on a NESTED folder row lands under its full path
    /// (the row's label is only the last segment).
    #[test]
    fn a_file_drops_into_a_nested_folder_by_full_path() {
        let mut w = Wiki::sample();
        w.drop_folder_on_row("runbooks", 0).expect("nest runbooks");
        let glossary = id_of(&w, "glossary.md");
        let rows = w.nav_rows();
        let target = rows
            .iter()
            .position(|r| r.path == "decisions/runbooks")
            .expect("nested folder row");
        w.drop_on_row(glossary, target).expect("drop");
        let rows = w.nav_rows();
        assert_eq!(
            rows.iter().find(|r| r.id == glossary).map(|r| r.depth),
            Some(2),
            "the file landed under decisions/runbooks"
        );
    }

    /// A base with a deep path grows the WHOLE ancestor chain of folder
    /// rows, not only the direct parent.
    #[test]
    fn set_base_creates_the_full_ancestor_chain() {
        let mut w = Wiki::empty();
        w.set_base(&[("a/b/c.md".to_string(), Some("x\n".to_string()))], 1);
        assert!(w.folders_named().contains(&"a".to_string()));
        assert!(w.folders_named().contains(&"a/b".to_string()));
        w.set_all_folders(true); // base folders start closed
        let rows = w.nav_rows();
        assert_eq!(rows.len(), 3, "a/, a/b/, c.md");
        assert_eq!(rows[2].depth, 2);
    }

    /// F2 renames whatever is marked — a file or a folder; clicking a
    /// folder marks it (exclusively with the file mark).
    #[test]
    fn f2_renames_the_marked_file_or_folder() {
        let mut w = Wiki::sample();
        let glossary = id_of(&w, "glossary.md");
        w.mark(glossary);
        w.rename_marked();
        assert_eq!(w.renaming(), Some(glossary));
        w.rename_cancel();
        w.mark_folder("decisions");
        assert_eq!(w.marked(), None, "folder mark clears the file mark");
        assert!(w.nav_rows().iter().any(|r| r.path == "decisions" && r.marked));
        w.rename_marked();
        assert_eq!(w.renaming_folder(), Some("decisions"));
        w.rename_cancel();
        // Enter toggles a marked folder shut; Del deletes it
        w.open_marked();
        assert!(
            !w.nav_rows().iter().any(|r| r.id == id_of(&w, "2026-06-14-relay.md")),
            "enter folded the marked folder shut"
        );
        w.delete_marked();
        assert!(w
            .nav_rows()
            .iter()
            .all(|r| r.path != "decisions" || r.status == Status::Unchanged));
    }

    /// Deleting a folder with a subtree of drafts removes everything;
    /// undo walks it back.
    #[test]
    fn deleting_a_nested_added_folder_removes_the_subtree() {
        let mut w = Wiki::empty();
        w.new_folder();
        w.rename_folder_commit("new-folder-1", "a").expect("rename");
        w.new_folder_in("a").expect("subfolder");
        let id = w.new_file_in("a/new-folder-1");
        w.rename_cancel();
        w.delete_folder("a");
        assert!(w.nav_rows().is_empty());
        w.undo().expect("undo folders");
        // the FIRST undo must restore the PARENT — the other order re-adds
        // an invisible orphaned child (review 2026-08-15 finding 1)
        assert!(
            w.nav_rows().iter().any(|r| r.path == "a"),
            "the first undo restores a visible row"
        );
        w.undo().expect("undo folders 2");
        w.undo().expect("undo file");
        assert!(
            w.nav_rows().iter().any(|r| r.id == id),
            "the draft file is back under its chain"
        );
    }
    // ---- the + Datei picker ------------------------------------------------

    #[test]
    fn an_image_becomes_an_inline_reference_and_anything_else_a_link() {
        let sum = "3f9a2c1b7e04d5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0";
        assert_eq!(
            file_ref_markup("Netzplan.png", "Image", sum).expect("markup"),
            "![Netzplan.png](upload:3f9a2c1b7e04)"
        );
        assert_eq!(
            file_ref_markup("Bericht Q3.pdf", "PDF", sum).expect("markup"),
            "[Bericht Q3.pdf](upload:3f9a2c1b7e04)"
        );
    }

    #[test]
    fn the_markup_reads_back_as_the_reference_it_names() {
        let sum = "ABCDEF0123456789".to_string() + &"0".repeat(48);
        let md = file_ref_markup("plan.png", "Image", &sum).expect("markup");
        let refs = molt_core::wiki_refs::file_refs(&md);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].hex, "abcdef012345", "the prefix folds to canonical hex");
        assert!(refs[0].image);
        assert!(refs[0].valid());
    }

    #[test]
    fn a_bracket_in_the_name_cannot_close_the_link_early() {
        let sum = "a".repeat(64);
        let md = file_ref_markup("re[dact]ed (v2).pdf", "PDF", &sum).expect("markup");
        let refs = molt_core::wiki_refs::file_refs(&md);
        assert_eq!(refs.len(), 1, "{md}");
        assert_eq!(refs[0].alt, "re[dact]ed (v2).pdf");
        assert_eq!(refs[0].hex, "aaaaaaaaaaaa");
    }

    #[test]
    fn a_share_without_a_usable_checksum_has_no_markup() {
        assert_eq!(file_ref_markup("a.png", "Image", ""), None, "a legacy share");
        assert_eq!(file_ref_markup("a.png", "Image", "3f9a2c1b"), None, "too short");
        assert_eq!(file_ref_markup("a.png", "Image", &"z".repeat(64)), None, "not hex");
        // a name that escapes to nothing still names the file by its hex
        assert_eq!(
            file_ref_markup("  ", "File", &"b".repeat(64)).expect("markup"),
            "[bbbbbbbbbbbb](upload:bbbbbbbbbbbb)"
        );
    }

    fn picker_doc(raw: &str) -> (Wiki, DocId) {
        let mut w = Wiki::empty();
        w.set_base(&[("a.md".to_string(), Some(raw.to_string()))], 1);
        let id = w.docs.first().expect("a.md").id;
        w.open(id);
        (w, id)
    }

    fn picks() -> Vec<FilePick> {
        vec![
            FilePick {
                name: "Netzplan.png".to_string(),
                member: "petra".to_string(),
                kind: "Image".to_string(),
                checksum: "1".repeat(64),
                detail: "12 KiB · by petra".to_string(),
                glyph: "🖼️".to_string(),
            },
            FilePick {
                name: "Bericht.pdf".to_string(),
                member: "walter".to_string(),
                kind: "PDF".to_string(),
                checksum: "2".repeat(64),
                detail: "1.2 MiB · by walter".to_string(),
                glyph: "📕".to_string(),
            },
        ]
    }

    #[test]
    fn the_picker_asks_once_and_filters_over_name_and_sharer() {
        let (mut w, _) = picker_doc("# A\n");
        assert!(!w.wants_files(), "closed, nothing to read");
        w.file_open();
        assert!(w.wants_files(), "open and empty: ask");
        assert!(!w.wants_files(), "…once - the answer is claimed");
        assert!(!w.file_loaded(), "no answer yet is not an empty republic");
        w.set_file_rows(picks());
        assert!(w.file_loaded());
        assert_eq!(w.file_rows().len(), 2);
        w.set_file_filter("bericht");
        assert_eq!(w.file_rows().len(), 1);
        assert_eq!(w.file_rows()[0].name, "Bericht.pdf");
        w.set_file_filter("PETRA");
        assert_eq!(w.file_rows()[0].name, "Netzplan.png", "the sharer filters too");
        w.file_close();
        assert!(!w.wants_files(), "closed again");
    }

    #[test]
    fn a_pick_lands_at_the_caret_and_closes_the_picker() {
        let (mut w, id) = picker_doc("# A\n\nSiehe hier.\n");
        w.editing = true;
        // right after "Siehe"
        w.set_cursor("# A\n\nSiehe".len());
        w.file_open();
        w.set_file_rows(picks());
        assert!(w.file_pick(&"1".repeat(64)));
        assert_eq!(
            w.doc(id).expect("doc").raw,
            "# A\n\nSiehe ![Netzplan.png](upload:111111111111) hier.\n"
        );
        assert_eq!(w.file_error(), "");
        assert!(!w.wants_files(), "the pick closed the picker");
    }

    #[test]
    fn a_pick_without_a_caret_lands_at_the_end_as_a_link() {
        let (mut w, id) = picker_doc("# A\n");
        w.file_open();
        w.set_file_rows(picks());
        assert!(w.file_pick(&"2".repeat(64)));
        assert_eq!(
            w.doc(id).expect("doc").raw,
            "# A\n\n[Bericht.pdf](upload:222222222222)\n"
        );
    }

    #[test]
    fn a_reference_the_parser_would_not_see_is_refused() {
        // an unclosed fence swallows the caret AND the end of the document
        let (mut w, id) = picker_doc("# A\n\n```\ncode\n");
        let before = w.doc(id).expect("doc").raw.clone();
        w.editing = true;
        w.set_cursor(before.len());
        w.file_open();
        w.set_file_rows(picks());
        assert!(!w.file_pick(&"1".repeat(64)));
        assert_eq!(w.file_error(), LINK_ERR_BODY);
        assert_eq!(w.doc(id).expect("doc").raw, before, "nothing was written");
    }
}
