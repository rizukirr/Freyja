//! Search by meaning over texts you add, for an agent or for your own code.

mod embedder;
mod index;
mod keyword;
mod store;
mod tool;

pub use embedder::{EmbedFuture, Embedder};
pub use index::{Document, Hit, Index};
pub use keyword::keywords;
pub use store::{InMemoryVectors, VectorStore};
pub use tool::IndexTool;
