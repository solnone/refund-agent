//! Pluggable attachment object storage adapters (local filesystem, S3-compatible `SigV4`, and in-memory).

mod s3;

use std::{
    collections::HashMap,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use domain::{AttachmentStorage, DomainError};
use tokio::fs;
use tracing::warn;
use uuid::Uuid;

use crate::config::{AppConfig, AppEnvironment, AttachmentStorageKind, ConfigError};

pub(crate) use s3::validate_s3_config_fields;
pub use s3::{
    S3CompatibleAttachmentStorage, S3SignInput, S3SignedHeaders, S3StorageConfig, sign_s3_request,
};

/// Validates a relative storage key against path traversal and unsafe characters.
pub fn validate_storage_key(key: &str) -> Result<(), DomainError> {
    let invalid_chars = key.is_empty()
        || key.contains('\\')
        || key.contains('\0')
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'));
    let invalid_segment = key
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..");
    if invalid_chars || invalid_segment {
        return Err(DomainError::Validation(format!(
            "invalid attachment storage key '{key}'"
        )));
    }
    Ok(())
}

/// Local filesystem implementation of [`AttachmentStorage`] suitable for single-node deployments.
#[derive(Debug, Clone)]
pub struct LocalFileAttachmentStorage {
    root_dir: PathBuf,
}

impl LocalFileAttachmentStorage {
    /// Creates a new storage rooted at `root_dir`.
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
        }
    }

    fn resolve_path(&self, storage_key: &str) -> Result<PathBuf, DomainError> {
        validate_storage_key(storage_key)?;
        Ok(self.root_dir.join(Path::new(storage_key)))
    }
}

#[async_trait]
impl AttachmentStorage for LocalFileAttachmentStorage {
    async fn put(
        &self,
        storage_key: &str,
        _content_type: &str,
        bytes: Vec<u8>,
    ) -> Result<(), DomainError> {
        let path = self.resolve_path(storage_key)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).await.map_err(|err| {
                DomainError::Infrastructure(format!(
                    "failed to create attachment directory '{}': {err}",
                    parent.display()
                ))
            })?;
        }
        let tmp_path = path.with_extension(format!("tmp-{}", Uuid::now_v7()));
        if let Err(err) = fs::write(&tmp_path, bytes).await {
            let _ = fs::remove_file(&tmp_path).await;
            return Err(DomainError::Infrastructure(format!(
                "failed to write temp attachment '{}': {err}",
                tmp_path.display()
            )));
        }
        if let Err(err) = fs::rename(&tmp_path, &path).await {
            let _ = fs::remove_file(&tmp_path).await;
            return Err(DomainError::Infrastructure(format!(
                "failed to finalize attachment '{}': {err}",
                path.display()
            )));
        }
        Ok(())
    }

    async fn get(&self, storage_key: &str) -> Result<Option<Vec<u8>>, DomainError> {
        let path = self.resolve_path(storage_key)?;
        match fs::read(&path).await {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(DomainError::Infrastructure(format!(
                "failed to read attachment '{}': {err}",
                path.display()
            ))),
        }
    }

    async fn delete(&self, storage_key: &str) -> Result<bool, DomainError> {
        let path = self.resolve_path(storage_key)?;
        match fs::remove_file(&path).await {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
            Err(err) => Err(DomainError::Infrastructure(format!(
                "failed to delete attachment '{}': {err}",
                path.display()
            ))),
        }
    }
}

/// Thread-safe in-memory [`AttachmentStorage`] for deterministic tests.
#[derive(Debug, Default, Clone)]
pub struct InMemoryAttachmentStorage {
    objects: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

impl InMemoryAttachmentStorage {
    /// Creates an empty in-memory attachment store.
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl AttachmentStorage for InMemoryAttachmentStorage {
    async fn put(
        &self,
        storage_key: &str,
        _content_type: &str,
        bytes: Vec<u8>,
    ) -> Result<(), DomainError> {
        validate_storage_key(storage_key)?;
        let mut guard = self
            .objects
            .lock()
            .map_err(|err| crate::internal::lock_err("attachment storage", err))?;
        guard.insert(storage_key.to_owned(), bytes);
        Ok(())
    }

    async fn get(&self, storage_key: &str) -> Result<Option<Vec<u8>>, DomainError> {
        validate_storage_key(storage_key)?;
        let guard = self
            .objects
            .lock()
            .map_err(|err| crate::internal::lock_err("attachment storage", err))?;
        Ok(guard.get(storage_key).cloned())
    }

    async fn delete(&self, storage_key: &str) -> Result<bool, DomainError> {
        validate_storage_key(storage_key)?;
        let mut guard = self
            .objects
            .lock()
            .map_err(|err| crate::internal::lock_err("attachment storage", err))?;
        Ok(guard.remove(storage_key).is_some())
    }
}

/// Constructs the configured [`AttachmentStorage`] adapter (`local` or `s3`).
pub(crate) fn build_attachment_storage(
    config: &AppConfig,
) -> Result<Arc<dyn AttachmentStorage>, ConfigError> {
    match config.attachment_storage_provider {
        AttachmentStorageKind::Local => {
            if config.app_env == AppEnvironment::Production {
                warn!(
                    "ATTACHMENT_STORAGE_PROVIDER=local in production; ensure a shared volume or switch to s3 for multi-replica deployments"
                );
            }
            Ok(Arc::new(LocalFileAttachmentStorage::new(
                &config.attachment_storage_dir,
            )))
        }
        AttachmentStorageKind::S3 => {
            let storage = S3CompatibleAttachmentStorage::new(config.s3_storage_config()?)?;
            Ok(Arc::new(storage))
        }
    }
}
