// SPDX-License-Identifier: GPL-3.0-or-later

//! The engine side of meaning search (`docs_archive/wiki/wiki_search.md`
//! §4-§7): the model folder's check and load OFF the actor, the section
//! vectors as a cache over the fold, and the fused search. Node-local: no
//! event, no envelope, no file, no request leaves the node (D1, D3).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use molt_core::{MoltError, Reply, WikiModelState};

use crate::wiki_index::semantic::{self, CheckError, Loaded, Mode, Vectors};
use crate::State;

/// Where the model check stands.
#[derive(Default)]
pub(crate) enum ModelState {
    #[default]
    None,
    Checking,
    Loading,
    Ready(Arc<Loaded>),
    Failed(String),
}

pub(crate) type ModelSlot = Arc<Mutex<Option<(u64, Result<Loaded, CheckError>)>>>;
/// `(build, (applied_epoch, generation), vectors)`.
pub(crate) type VectorSlot = Arc<Mutex<Option<(u64, (u64, u64), Vectors)>>>;

/// Above this many changed paths the vectors rebuild off the actor.
const ON_ACTOR_PATHS: usize = 16;

/// Park a check's outcome for the actor unless a newer check already did.
pub(crate) fn stage_model(slot: &ModelSlot, generation: u64, outcome: Result<Loaded, CheckError>) {
    if let Ok(mut s) = slot.lock() {
        if s.as_ref().map_or(true, |(g, _)| *g < generation) {
            *s = Some((generation, outcome));
        }
    }
}

/// Park a vectors build for the actor unless a later build already did.
pub(crate) fn stage_vectors(slot: &VectorSlot, build: u64, at: (u64, u64), vectors: Vectors) {
    if let Ok(mut s) = slot.lock() {
        if s.as_ref().map_or(true, |(b, ..)| *b < build) {
            *s = Some((build, at, vectors));
        }
    }
}

/// The meaning search's per-node state.
#[derive(Default)]
pub(crate) struct Meaning {
    /// Bumped per check; a late result of an older one is dropped.
    pub(crate) generation: u64,
    dir: String,
    pub(crate) state: ModelState,
    pub(crate) staging: ModelSlot,
    pub(crate) vectors: Option<Vectors>,
    /// Bumped per check and per wiki change the vectors cannot follow.
    vectors_generation: u64,
    /// `(applied_epoch, vectors_generation)` the vectors describe.
    vectors_at: (u64, u64),
    /// Paths changed since the vectors last caught up.
    pub(crate) dirty: BTreeSet<String>,
    pub(crate) building: Option<(u64, u64)>,
    builds: u64,
    pub(crate) vectors_staging: VectorSlot,
}

impl Meaning {
    /// Forget the vectors and whatever build is still under way for them.
    pub(crate) fn drop_vectors(&mut self) {
        self.vectors = None;
        self.dirty.clear();
        self.vectors_generation += 1;
    }
}

fn info(pin: &semantic::PinnedModel) -> molt_core::WikiModelInfo {
    let files = [&pin.tokenizer, &pin.matrix]
        .into_iter()
        .flat_map(|f| {
            f.versions.iter().map(|(bytes, sha)| molt_core::WikiModelFile {
                name: f.name.to_string(),
                bytes: *bytes,
                sha256: (*sha).to_string(),
            })
        })
        .collect();
    molt_core::WikiModelInfo {
        name: pin.name.to_string(),
        publisher: pin.publisher.to_string(),
        licence: pin.licence.to_string(),
        languages: pin.languages.to_string(),
        dims: pin.dims,
        source: pin.source.to_string(),
        files,
    }
}

impl State {
    /// Check the folder in `[wiki] model_dir` again, dropping the old model.
    pub(crate) fn start_wiki_model_check(&mut self) {
        let m = &mut self.meaning;
        m.generation += 1;
        m.drop_vectors();
        m.dir = self.session.settings.wiki_model_dir.trim().to_string();
        if m.dir.is_empty() {
            m.state = ModelState::None;
            return;
        }
        m.state = ModelState::Checking;
        let generation = m.generation;
        let dir = std::path::PathBuf::from(&m.dir);
        let Some(cmd_tx) = self.cmd_tx.upgrade() else {
            // no actor to go off (a test harness): nothing to stall
            let outcome = semantic::verify(&dir, &semantic::pins()).and_then(semantic::load);
            self.install_wiki_model(generation, outcome);
            return;
        };
        let staging = m.staging.clone();
        tokio::spawn(async move {
            let pins = semantic::pins();
            let outcome = match tokio::task::spawn_blocking(move || semantic::verify(&dir, &pins)).await {
                Ok(Ok(verified)) => {
                    crate::send_internal(&cmd_tx, molt_core::Command::NetWikiModel { generation, loading: true }).await;
                    tokio::task::spawn_blocking(move || semantic::load(verified))
                        .await
                        .unwrap_or(Err(CheckError::Load))
                }
                Ok(Err(e)) => Err(e),
                Err(_) => Err(CheckError::Load),
            };
            stage_model(&staging, generation, outcome);
            crate::send_internal(&cmd_tx, molt_core::Command::NetWikiModel { generation, loading: false }).await;
        });
    }

    fn install_wiki_model(&mut self, generation: u64, outcome: Result<Loaded, CheckError>) {
        if generation != self.meaning.generation {
            return;
        }
        self.meaning.state = match outcome {
            Ok(loaded) => {
                tracing::info!(model = loaded.pin.name, "wiki model ready");
                ModelState::Ready(Arc::new(loaded))
            }
            Err(e) => {
                tracing::info!(reason = %e, "wiki model refused");
                ModelState::Failed(e.to_string())
            }
        };
    }

    /// [`molt_core::Command::NetWikiModel`].
    pub(crate) fn cmd_net_wiki_model(&mut self, generation: u64, loading: bool) -> Result<Reply, MoltError> {
        let current = self.meaning.generation;
        let answer = !loading && generation == current;
        // an older check's outcome is no answer; it must not stay parked either
        let taken = self.meaning.staging.lock().ok().and_then(|mut s| {
            let g = s.as_ref().map(|(g, _)| *g)?;
            (g != current || answer).then(|| s.take()).flatten()
        });
        if generation != current {
            return Ok(Reply::Ack);
        }
        if loading {
            self.meaning.state = ModelState::Loading;
        } else {
            match taken {
                Some((g, outcome)) if g == current => self.install_wiki_model(g, outcome),
                _ => self.meaning.state = ModelState::Failed(CheckError::Load.to_string()),
            }
        }
        self.emit_session(molt_core::SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// What a vectors build describes.
    pub(crate) fn vectors_stamp(&self) -> (u64, u64) {
        (self.applied_epoch, self.meaning.vectors_generation)
    }

    /// [`molt_core::WikiSearchView::model`].
    pub(crate) fn wiki_model_view(&self) -> WikiModelState {
        let m = &self.meaning;
        let (state, name, reason) = match &m.state {
            ModelState::None => ("none", "", String::new()),
            ModelState::Checking => ("checking", "", String::new()),
            ModelState::Loading => ("loading", "", String::new()),
            ModelState::Ready(l) => ("ready", l.pin.name, String::new()),
            ModelState::Failed(r) => ("failed", "", r.clone()),
        };
        WikiModelState { dir: m.dir.clone(), state: state.to_string(), name: name.to_string(), reason }
    }

    /// [`molt_core::Command::WikiModels`].
    pub(crate) fn cmd_wiki_models(&self) -> Result<Reply, MoltError> {
        Ok(Reply::WikiModels {
            models: semantic::MODELS.iter().map(info).collect(),
            current: self.wiki_model_view(),
        })
    }

    /// The model a meaning search runs on, or the refusal.
    pub(crate) fn meaning_model(&self) -> Result<Arc<Loaded>, MoltError> {
        let ModelState::Ready(loaded) = &self.meaning.state else {
            return Err(MoltError::BadPayload("no model on this seat".to_string()));
        };
        if !self.session.settings.wiki_semantic {
            return Err(MoltError::BadPayload("meaning search is off: [wiki] semantic".to_string()));
        }
        Ok(loaded.clone())
    }

    /// Bring the vectors up to the fold: a few changed paths ON the actor
    /// over the fold cache, more (or a wholesale move) dropped for a
    /// rebuild off it.
    fn refresh_wiki_vectors(&mut self, loaded: &Loaded) {
        let at = self.vectors_stamp();
        if self.meaning.vectors.is_some() && self.meaning.vectors_at != at {
            self.meaning.vectors = None;
        }
        if self.meaning.vectors.is_none() || self.meaning.dirty.is_empty() {
            return;
        }
        if self.meaning.dirty.len() > ON_ACTOR_PATHS {
            self.meaning.drop_vectors();
            return;
        }
        self.refresh_wiki_cache();
        let Some(cache) = self.wiki_cache.take() else {
            self.meaning.drop_vectors();
            return;
        };
        let dirty = std::mem::take(&mut self.meaning.dirty);
        if let Some(v) = self.meaning.vectors.as_mut() {
            v.update(&loaded.model, &cache.tree, &dirty);
        }
        self.wiki_cache = Some(cache);
    }

    /// Build the vectors OFF the actor, one build at a time.
    fn spawn_wiki_vectors_build(&mut self, loaded: Arc<Loaded>) {
        let at = self.vectors_stamp();
        if self.meaning.building == Some(at) {
            return;
        }
        let Ok(tree) = self.wiki_tree() else {
            return;
        };
        // a build starts from the whole tree: what changed before it is in it
        self.meaning.dirty.clear();
        let Some(cmd_tx) = self.cmd_tx.upgrade() else {
            self.meaning.vectors = Some(Vectors::build(&loaded.model, &tree));
            self.meaning.vectors_at = at;
            return;
        };
        self.meaning.building = Some(at);
        self.meaning.builds += 1;
        let build = self.meaning.builds;
        let staging = self.meaning.vectors_staging.clone();
        tokio::spawn(async move {
            if let Ok(v) = tokio::task::spawn_blocking(move || Vectors::build(&loaded.model, &tree)).await {
                stage_vectors(&staging, build, at, v);
            }
            crate::send_internal(&cmd_tx, molt_core::Command::NetWikiVectorsReady { epoch: at.0, generation: at.1 })
                .await;
        });
    }

    /// [`molt_core::Command::NetWikiVectorsReady`].
    pub(crate) fn cmd_net_wiki_vectors_ready(&mut self, epoch: u64, generation: u64) -> Result<Reply, MoltError> {
        if self.meaning.building == Some((epoch, generation)) {
            self.meaning.building = None;
        }
        let taken = self.meaning.vectors_staging.lock().ok().and_then(|mut s| s.take());
        if let Some((_, (e, g), v)) = taken {
            if (e, g) == self.vectors_stamp() {
                self.meaning.vectors = Some(v);
                self.meaning.vectors_at = (e, g);
                if let ModelState::Ready(loaded) = &self.meaning.state {
                    let loaded = loaded.clone();
                    self.refresh_wiki_vectors(&loaded);
                }
                // the Settings meaning row's size
                self.emit_session(molt_core::SessionScope::Full);
            }
        }
        Ok(Reply::Ack)
    }

    /// The fused ranking of a meaning search, or `None` while the vectors
    /// build. `lexical` is the word side's top [`semantic::DEPTH`].
    pub(crate) fn meaning_ranking(
        &mut self,
        mode: Mode,
        loaded: Arc<Loaded>,
        query: &str,
        lexical: &[String],
        allowed: Option<&BTreeSet<String>>,
    ) -> Option<Vec<semantic::Fused>> {
        self.refresh_wiki_vectors(&loaded);
        if self.meaning.vectors.is_none() {
            self.spawn_wiki_vectors_build(loaded.clone());
        }
        let vectors = self.meaning.vectors.as_ref()?;
        let semantic = if query.trim().is_empty() {
            Vec::new()
        } else {
            vectors.rank(&loaded.model.encode_single(query), allowed, semantic::DEPTH)
        };
        Some(semantic::fuse(mode, lexical, &semantic))
    }
}
