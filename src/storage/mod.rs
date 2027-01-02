//! Storage system for statusline-pro
//!
//! Provides persistent storage for session snapshots and incremental metrics.

mod manager;
mod project_resolver;
mod types;

pub use manager::StorageManager;
pub use project_resolver::ProjectResolver;
pub use types::*;

use crate::config::StorageConfig as SettingsConfig;
use anyhow::Result;
use std::path::PathBuf;
use std::sync::{LazyLock, RwLock};
use tokio::task;

#[derive(Debug, Clone, Default)]
struct StorageRuntimeState {
    config: types::StorageConfig,
    project_id: Option<String>,
}

static STORAGE_RUNTIME: LazyLock<RwLock<StorageRuntimeState>> =
    LazyLock::new(|| RwLock::new(StorageRuntimeState::default()));

fn runtime_config() -> types::StorageConfig {
    STORAGE_RUNTIME
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .config
        .clone()
}

fn runtime_project_id() -> Option<String> {
    STORAGE_RUNTIME
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .project_id
        .clone()
}

fn update_runtime_config(config: types::StorageConfig) {
    if let Ok(mut state) = STORAGE_RUNTIME.write() {
        state.config = config;
    }
}

fn update_runtime_project_id(project_id: Option<String>) {
    if let Ok(mut state) = STORAGE_RUNTIME.write() {
        state.project_id = project_id;
    }
}

fn convert_settings(settings: &SettingsConfig) -> types::StorageConfig {
    let storage_path = std::env::var("STATUSLINE_STORAGE_PATH")
        .ok()
        .map(PathBuf::from);

    types::StorageConfig {
        enable_conversation_tracking: settings.enable_conversation_tracking,
        storage_path,
        enable_cost_persistence: settings.enable_cost_persistence,
        session_expiry_days: Some(settings.session_expiry_days),
        enable_startup_cleanup: settings.enable_startup_cleanup,
    }
}

/// Initialize the storage system with optional project ID and configuration settings
///
/// # Errors
///
/// Returns an error if storage directories cannot be created or if cleanup of
/// existing sessions fails.
pub async fn initialize_storage_with_settings(
    project_id: Option<String>,
    settings: &SettingsConfig,
) -> Result<()> {
    let storage_config = convert_settings(settings);
    update_runtime_config(storage_config.clone());

    if let Some(ref id) = project_id {
        update_runtime_project_id(Some(id.clone()));
    }

    let mut manager = StorageManager::new()?;

    if let Some(id) = project_id.clone() {
        manager.set_project_id(&id);
    }

    manager.ensure_directories()?;

    if storage_config.enable_startup_cleanup {
        manager.cleanup_old_sessions().await?;
    }

    Ok(())
}

/// Initialize the storage system using default settings
///
/// # Errors
///
/// Propagates errors from [`initialize_storage_with_settings`].
pub async fn initialize_storage(project_id: Option<String>) -> Result<()> {
    initialize_storage_with_settings(project_id, &SettingsConfig::default()).await
}

pub(crate) fn current_runtime_config() -> types::StorageConfig {
    runtime_config()
}

pub(crate) fn current_runtime_project_id() -> Option<String> {
    runtime_project_id()
}

pub(crate) fn set_runtime_project_id(project_id: Option<String>) {
    update_runtime_project_id(project_id);
}

/// Update session snapshot from Claude Code input data.
///
/// # Errors
///
/// Returns an error when snapshot persistence fails or when storage manager
/// operations encounter I/O errors.
pub async fn update_session_snapshot(input_data: &serde_json::Value) -> Result<()> {
    let payload = input_data.clone();
    task::spawn_blocking(move || {
        let manager = StorageManager::new()?;
        manager.update_snapshot_from_value(&payload)?;
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    Ok(())
}

/// Get session cost display (single session mode)
/// Retrieve cost metrics for a given session.
///
/// # Errors
///
/// Returns an error when the underlying storage manager fails to load
/// snapshot data or when snapshot updates cannot be persisted.
pub async fn get_session_cost_display(session_id: &str) -> Result<f64> {
    let session_id = session_id.to_string();
    let snapshot = task::spawn_blocking(move || {
        let manager = StorageManager::new()?;
        manager.get_snapshot(&session_id)
    })
    .await??;

    Ok(snapshot.map_or(0.0, |snap| snap.history.cost.total.total_cost_usd))
}

/// Get conversation cost display (conversation mode)
/// Retrieve conversation-level cost metrics.
///
/// # Errors
///
/// Returns an error when snapshot loading or persistence fails within the
/// storage manager.
pub async fn get_conversation_cost_display(session_id: &str) -> Result<f64> {
    get_session_cost_display(session_id).await
}

/// Retrieve cached token usage for a session.
/// Retrieve token history for a given session.
///
/// # Errors
///
/// Returns an error when snapshot data cannot be loaded or parsed from disk.
pub async fn get_session_tokens(session_id: &str) -> Result<Option<TokenHistory>> {
    let session_id = session_id.to_string();
    let snapshot = task::spawn_blocking(move || {
        let manager = StorageManager::new()?;
        manager.get_snapshot(&session_id)
    })
    .await??;

    Ok(snapshot.and_then(|snap| snap.history.tokens))
}

/// Retrieve the decayed output speed (tokens per second) of recent requests.
///
/// # Errors
///
/// Returns an error when snapshot data cannot be loaded or parsed from disk.
pub async fn get_session_output_speed(session_id: &str) -> Result<Option<f64>> {
    let session_id = session_id.to_string();
    let snapshot = task::spawn_blocking(move || {
        let manager = StorageManager::new()?;
        manager.get_snapshot(&session_id)
    })
    .await??;

    Ok(snapshot.and_then(|snap| snap.history.output_speed.tokens_per_second()))
}
