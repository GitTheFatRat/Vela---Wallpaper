use std::path::PathBuf;

use thiserror::Error;

/// Error type shared across `vela-core` operations.
#[derive(Debug, Error)]
pub enum VelaError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to parse config TOML at {path}: {source}")]
    ConfigParse {
        path: PathBuf,
        #[source]
        source: Box<toml::de::Error>,
    },

    #[error("failed to serialize config TOML: {source}")]
    ConfigSerialize {
        #[source]
        source: toml::ser::Error,
    },

    #[error("invalid package manifest: {reason}")]
    InvalidPackageManifest { reason: String },

    #[error("failed to parse package manifest TOML: {source}")]
    PackageManifestParse {
        #[source]
        source: Box<toml::de::Error>,
    },

    #[error("unsafe or invalid asset path '{path}': {reason}")]
    InvalidAssetPath { path: String, reason: String },

    #[error("package asset missing or outside package root: {path}")]
    InvalidPackageAsset { path: PathBuf },

    #[error("package file exceeds size limit at {path} ({actual_bytes} > {limit_bytes} bytes)")]
    PackageFileTooLarge {
        path: PathBuf,
        actual_bytes: u64,
        limit_bytes: u64,
    },

    #[error("failed to parse locale TOML: {source}")]
    LocaleParse {
        #[source]
        source: Box<toml::de::Error>,
    },

    #[error("IPC frame size {size} exceeds maximum {limit} bytes")]
    IpcFrameTooLarge { size: usize, limit: usize },

    #[error("IPC serialization error: {source}")]
    IpcJson {
        #[source]
        source: serde_json::Error,
    },

    #[error("IPC stream ended unexpectedly")]
    IpcUnexpectedEof,
}
