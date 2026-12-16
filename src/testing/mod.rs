//! Models, embedders and checks for testing with no network, key or spend.

mod cassette;
mod conformance;
mod embedder;
mod recorder;
mod scripted;

#[cfg(test)]
pub(crate) mod fixtures;

pub use cassette::Cassette;
pub use conformance::{keyword_search_conformance, storage_conformance, vector_store_conformance};
pub use embedder::HashEmbedder;
pub use recorder::Recorder;
pub use scripted::ScriptedModel;
