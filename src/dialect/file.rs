//! A file or audio part, read once for every dialect: a `data:` URI or a link.

use crate::endpoint::EndpointConfig;
use crate::error::Error;
use serde::Serialize;

/// Base64 audio and its format, `wav` or `mp3`: the `input_audio` object of
/// both OpenAI formats.
#[derive(Serialize)]
pub(crate) struct AudioWire<'a> {
    pub data: &'a str,
    pub format: &'a str,
}

/// Where a file comes from.
pub(crate) enum Source<'a> {
    /// The bytes, still base64, and their media type, split from a `data:`
    /// URI in place so the payload is never copied.
    Data { media_type: &'a str, data: &'a str },
    /// A link the provider downloads.
    Link(&'a str),
}

/// Reads a file part. A `data:` URI that is not `data:<type>;base64,<data>`
/// fails here, before any request is sent.
pub(crate) fn source<'a>(url: &'a str, config: &EndpointConfig) -> Result<Source<'a>, Error> {
    let Some(rest) = url.strip_prefix("data:") else {
        return Ok(Source::Link(url));
    };
    let invalid = || Error::InvalidRequest {
        endpoint: config.name.clone(),
        message: "file data URIs must be of the form 'data:<media-type>;base64,<data>'".into(),
    };
    let (media_type, data) = rest.split_once(',').ok_or_else(invalid)?;
    let media_type = media_type.strip_suffix(";base64").ok_or_else(invalid)?;
    Ok(Source::Data { media_type, data })
}

/// A file name for a media type, for the OpenAI formats, which want one with
/// the bytes and read the type from its extension.
pub(crate) fn name(media_type: &str) -> String {
    match extension(media_type) {
        Some(extension) => format!("document.{extension}"),
        None => "document".to_string(),
    }
}

/// The media type of a link, from the extension of its path, for Gemini,
/// which wants one with a link. `None` leaves it to the server.
pub(crate) fn link_media_type(url: &str) -> Option<&'static str> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let extension = path.rsplit_once('.')?.1.to_ascii_lowercase();
    TYPES
        .iter()
        .find(|(_, known)| *known == extension)
        .map(|(media_type, _)| *media_type)
}

/// The format name the OpenAI audio part wants, `wav` or `mp3`, from a media
/// type. Any other type is sent as the part after the slash, and the
/// endpoint answers.
pub(crate) fn audio_format(media_type: &str) -> &str {
    let media_type = essence(media_type);
    match media_type.to_ascii_lowercase().as_str() {
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/mpeg" | "audio/mp3" => "mp3",
        _ => media_type
            .split_once('/')
            .map_or(media_type, |(_, sub)| sub),
    }
}

/// The type without parameters: `text/plain` of `text/plain; charset=utf-8`.
pub(crate) fn essence(media_type: &str) -> &str {
    media_type.split(';').next().unwrap_or(media_type).trim()
}

fn extension(media_type: &str) -> Option<&'static str> {
    TYPES
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(essence(media_type)))
        .map(|(_, extension)| *extension)
}

/// Media types and the extension each is saved under.
const TYPES: &[(&str, &str)] = &[
    ("application/pdf", "pdf"),
    ("text/plain", "txt"),
    ("text/markdown", "md"),
    ("text/html", "html"),
    ("text/csv", "csv"),
    ("application/json", "json"),
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/gif", "gif"),
    ("image/webp", "webp"),
    ("audio/wav", "wav"),
    ("audio/mpeg", "mp3"),
    ("audio/ogg", "ogg"),
    ("audio/flac", "flac"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EndpointPreset;

    #[test]
    fn a_data_uri_splits_and_a_link_passes() {
        let config = EndpointPreset::OpenAi.config();
        match source("data:application/pdf;base64,JVBERg==", &config).unwrap() {
            Source::Data { media_type, data } => {
                assert_eq!((media_type, data), ("application/pdf", "JVBERg=="));
            }
            Source::Link(_) => panic!("a data URI is not a link"),
        }
        assert!(matches!(
            source("https://e.test/a.pdf", &config).unwrap(),
            Source::Link("https://e.test/a.pdf")
        ));
        assert!(source("data:application/pdf,plain", &config).is_err());
    }

    #[test]
    fn names_and_link_types_come_from_the_table() {
        assert_eq!(name("application/pdf"), "document.pdf");
        assert_eq!(name("application/x-unknown"), "document");
        assert_eq!(
            link_media_type("https://e.test/a/B.PDF?x=1"),
            Some("application/pdf")
        );
        assert_eq!(link_media_type("https://e.test/report"), None);
        assert_eq!(audio_format("audio/mpeg"), "mp3");
        assert_eq!(audio_format("audio/x-wav"), "wav");
        assert_eq!(audio_format("audio/flac"), "flac");
        assert_eq!(audio_format("audio/wav; codecs=1"), "wav");
        assert_eq!(name("application/pdf; version=1.7"), "document.pdf");
    }
}
