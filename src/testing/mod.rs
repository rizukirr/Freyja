//! Checks a crate outside Freyja runs against its own implementations.

mod conformance;
mod recorder;
mod scripted;

#[cfg(test)]
pub(crate) mod fixtures;

pub use conformance::{storage_conformance, vector_store_conformance};
pub use recorder::Recorder;
pub use scripted::ScriptedModel;
