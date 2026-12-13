// SPDX-License-Identifier: GPL-3.0-or-later

//! Derived INDEXES over the folded wiki base
//! (`docs_archive/memory/knowledge_base_scale.md` §4.4-§4.6): front matter, the
//! link graph and full text. Every one of them is a cache over the fold —
//! rebuilt from it, never consensus input, never persisted.
//!
//! Pure functions only; the engine owns the state that holds their results.

pub(crate) mod analysis;
pub(crate) mod detail;
pub(crate) mod front_matter;
pub(crate) mod graph;
// read by `wiki_health` from O4 on (docs/03_wiki_ontology_schema.md §9)
#[allow(dead_code)]
pub(crate) mod ontology;
pub(crate) mod search;
pub(crate) mod semantic;

#[cfg(test)]
mod eval;
