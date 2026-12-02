//! The trait that turns text into vectors, and its implementation for `Client`.

use crate::{Client, EmbedRequest, Embeddings, Error};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// The future [`Embedder::embed`] returns.
pub type EmbedFuture<'a> = Pin<Box<dyn Future<Output = Result<Embeddings, Error>> + Send + 'a>>;

/// Something that turns text into vectors.
///
/// [`Client`] is one. Implement it for a test double or a local model.
pub trait Embedder: Send + Sync {
    /// Embeds every input of `request`, one vector each, in order.
    fn embed<'a>(&'a self, request: &'a EmbedRequest) -> EmbedFuture<'a>;
}

impl Embedder for Client {
    fn embed<'a>(&'a self, request: &'a EmbedRequest) -> EmbedFuture<'a> {
        Box::pin(Client::embed(self, request))
    }
}

impl<T: Embedder + ?Sized> Embedder for Arc<T> {
    fn embed<'a>(&'a self, request: &'a EmbedRequest) -> EmbedFuture<'a> {
        (**self).embed(request)
    }
}
