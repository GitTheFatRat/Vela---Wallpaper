// Media modules are verified headless by unit tests in Phase 2 and wired into the daemon in Phase 3.
#![allow(dead_code)]

pub mod audio;
pub mod image;
pub mod native_video;
pub mod playback;
pub mod video;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum MediaError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("image decode error: {reason}")]
    ImageDecode { reason: String },

    #[error("image contains no decodable frames")]
    EmptyImage,

    #[error("video decoder error ({backend}): {reason}")]
    VideoDecode { backend: String, reason: String },
}
