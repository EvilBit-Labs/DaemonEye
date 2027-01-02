//! Collector configuration for daemoneye-agent.
//!
//! This module loads and validates the collector configuration; the agent reads
//! it from [`DEFAULT_COLLECTORS_CONFIG_PATH`]. The configuration defines which
//! collectors the agent expects, their binary paths, and collector-specific
//! settings. [`CollectorsConfig::load_optional`] treats a missing file as no
//! collectors; any other load failure is an error.
//!
//! # Configuration Format
//!
//! ```json
//! {
//!   "collectors": [
//!     {
//!       "id": "procmond",
//!       "collector_type": "process-monitor",
//!       "binary_path": "/usr/bin/procmond",
//!       "enabled": true,
//!       "auto_restart": true,
//!       "startup_timeout_secs": 60,
//!       "config": {
//!         "collection_interval_secs": 30,
//!         "enhanced_metadata": true,
//!         "compute_hashes": false
//!       }
//!     }
//!   ]
//! }
//! ```

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use thiserror::Error;
use tracing::info;

/// Default path for collector configuration file.
#[cfg(unix)]
pub const DEFAULT_COLLECTORS_CONFIG_PATH: &str = "/etc/daemoneye/collectors.json";

#[cfg(windows)]
pub const DEFAULT_COLLECTORS_CONFIG_PATH: &str = r"C:\ProgramData\DaemonEye\config\collectors.json";

/// Default startup timeout for collectors in seconds.
pub const DEFAULT_STARTUP_TIMEOUT_SECS: u64 = 60;

/// Default heartbeat interval for collectors in seconds.
pub const DEFAULT_HEARTBEAT_INTERVAL_SECS: u64 = 30;

/// Errors that can occur when loading or validating collector configuration.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CollectorConfigError {
    /// Configuration file not found.
    #[error("collector configuration file not found: {path}")]
    FileNotFound { path: PathBuf },

    /// Failed to read configuration file.
    #[error("failed to read collector configuration: {0}")]
    IoError(#[from] std::io::Error),

    /// Failed to parse JSON configuration.
    #[error("failed to parse collector configuration: {0}")]
    ParseError(#[from] serde_json::Error),

    /// Configuration validation failed.
    #[error("collector configuration validation failed: {message}")]
    ValidationError { message: String },

    /// Collector binary does not exist.
    #[error("binary for collector '{id}' not found: {path}")]
    BinaryNotFound { id: String, path: PathBuf },

    /// Collector binary path is not a regular file or, on Unix, has no execute bit.
    #[error("binary for collector '{id}' is not executable: {path}")]
    BinaryNotExecutable { id: String, path: PathBuf },

    /// Collector binary could not be examined.
    #[error("binary for collector '{id}' could not be examined: {path}: {source}")]
    BinaryUnreadable {
        id: String,
        path: PathBuf,
        source: std::io::Error,
    },

    /// Duplicate collector ID.
    #[error("duplicate collector ID: {id}")]
    DuplicateCollectorId { id: String },
}

/// Root configuration structure for collectors.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CollectorsConfig {
    /// List of collector configurations.
    #[serde(default)]
    pub collectors: Vec<CollectorEntry>,
}

/// Configuration for a single collector.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CollectorEntry {
    /// Unique identifier for this collector instance.
    pub id: String,

    /// Type of collector (e.g., "process-monitor", "network-monitor").
    pub collector_type: String,

    /// Path to the collector binary.
    pub binary_path: PathBuf,

    /// Whether this collector is enabled.
    #[serde(default = "default_enabled")]
    pub enabled: bool,

    /// Whether to automatically restart the collector on failure.
    #[serde(default)]
    pub auto_restart: bool,

    /// Startup timeout in seconds (how long to wait for "ready" status).
    #[serde(default = "default_startup_timeout")]
    pub startup_timeout_secs: u64,

    /// Heartbeat interval in seconds.
    #[serde(default = "default_heartbeat_interval")]
    pub heartbeat_interval_secs: u64,

    /// Collector-specific configuration (passed to collector via environment or config file).
    #[serde(default)]
    pub config: HashMap<String, serde_json::Value>,
}

const fn default_enabled() -> bool {
    true
}

const fn default_startup_timeout() -> u64 {
    DEFAULT_STARTUP_TIMEOUT_SECS
}

const fn default_heartbeat_interval() -> u64 {
    DEFAULT_HEARTBEAT_INTERVAL_SECS
}

/// Whether any execute bit is set.
#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

/// Windows has no execute bit, so every file passes.
#[cfg(not(unix))]
const fn is_executable(_metadata: &std::fs::Metadata) -> bool {
    true
}

impl CollectorsConfig {
    /// Load collector configuration from a file path.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The file does not exist or cannot be read
    /// - The JSON is malformed or contains an unknown key
    /// - Validation fails (e.g., duplicate IDs, or an enabled collector's binary that is
    ///   missing, not an executable regular file, or cannot be examined)
    pub fn load_from_file(path: &Path) -> Result<Self, CollectorConfigError> {
        // Read without an `exists()` pre-check: that reports any stat failure as absence.
        let content = std::fs::read_to_string(path).map_err(|e| {
            // A dangling symlink also reads as not found; the link itself shows a file was intended.
            if e.kind() == std::io::ErrorKind::NotFound && path.symlink_metadata().is_err() {
                CollectorConfigError::FileNotFound {
                    path: path.to_path_buf(),
                }
            } else {
                CollectorConfigError::IoError(e)
            }
        })?;
        let config: Self = serde_json::from_str(&content)?;

        config.validate()?;

        info!(
            path = %path.display(),
            collector_count = config.collectors.len(),
            "Loaded collector configuration"
        );

        Ok(config)
    }

    /// Load collector configuration, treating a missing file as an empty configuration.
    ///
    /// # Errors
    ///
    /// Returns every [`Self::load_from_file`] error except [`CollectorConfigError::FileNotFound`].
    pub fn load_optional(path: &Path) -> Result<Self, CollectorConfigError> {
        match Self::load_from_file(path) {
            Err(CollectorConfigError::FileNotFound { .. }) => {
                info!(
                    path = %path.display(),
                    "Collector configuration file not found, using empty configuration"
                );
                Ok(Self::default())
            }
            other => other,
        }
    }

    /// Validate the configuration.
    ///
    /// Checks for:
    /// - Duplicate collector IDs
    /// - Empty collector IDs or types
    /// - Binary path existence and executability (for enabled collectors)
    pub fn validate(&self) -> Result<(), CollectorConfigError> {
        let mut seen_ids = std::collections::HashSet::new();

        for collector in &self.collectors {
            // Check for empty ID
            if collector.id.trim().is_empty() {
                return Err(CollectorConfigError::ValidationError {
                    message: "collector ID cannot be empty".to_owned(),
                });
            }

            // Check for empty type
            if collector.collector_type.trim().is_empty() {
                return Err(CollectorConfigError::ValidationError {
                    message: format!(
                        "collector type cannot be empty for collector '{}'",
                        collector.id
                    ),
                });
            }

            // Check for duplicate IDs
            if !seen_ids.insert(&collector.id) {
                return Err(CollectorConfigError::DuplicateCollectorId {
                    id: collector.id.clone(),
                });
            }

            // Validate binary path for enabled collectors
            if collector.enabled {
                Self::validate_binary_path(&collector.binary_path, &collector.id)?;
            }

            // Validate timeout values
            if collector.startup_timeout_secs == 0 {
                return Err(CollectorConfigError::ValidationError {
                    message: format!(
                        "startup_timeout_secs must be greater than 0 for collector '{}'",
                        collector.id
                    ),
                });
            }

            if collector.heartbeat_interval_secs == 0 {
                return Err(CollectorConfigError::ValidationError {
                    message: format!(
                        "heartbeat_interval_secs must be greater than 0 for collector '{}'",
                        collector.id
                    ),
                });
            }
        }

        Ok(())
    }

    /// Require a regular file, with an execute bit on Unix.
    fn validate_binary_path(binary: &Path, collector_id: &str) -> Result<(), CollectorConfigError> {
        let id = collector_id.to_owned();
        let path = binary.to_path_buf();

        match std::fs::metadata(binary) {
            Ok(metadata) if metadata.is_file() && is_executable(&metadata) => Ok(()),
            Ok(_) => Err(CollectorConfigError::BinaryNotExecutable { id, path }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(CollectorConfigError::BinaryNotFound { id, path })
            }
            Err(source) => Err(CollectorConfigError::BinaryUnreadable { id, path, source }),
        }
    }

    /// Get all enabled collectors.
    pub fn enabled_collectors(&self) -> impl Iterator<Item = &CollectorEntry> {
        self.collectors.iter().filter(|c| c.enabled)
    }

    /// Get a collector by ID.
    pub fn get_collector(&self, id: &str) -> Option<&CollectorEntry> {
        self.collectors.iter().find(|c| c.id == id)
    }

    /// Get the number of enabled collectors.
    pub fn enabled_count(&self) -> usize {
        self.collectors.iter().filter(|c| c.enabled).count()
    }

    /// Get all collector IDs (enabled and disabled).
    pub fn collector_ids(&self) -> Vec<&str> {
        self.collectors.iter().map(|c| c.id.as_str()).collect()
    }

    /// Get all enabled collector IDs.
    pub fn enabled_collector_ids(&self) -> Vec<&str> {
        self.collectors
            .iter()
            .filter(|c| c.enabled)
            .map(|c| c.id.as_str())
            .collect()
    }
}

impl CollectorEntry {
    /// Create a new collector entry with minimal required fields.
    pub fn new(
        id: impl Into<String>,
        collector_type: impl Into<String>,
        binary_path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            id: id.into(),
            collector_type: collector_type.into(),
            binary_path: binary_path.into(),
            enabled: true,
            auto_restart: false,
            startup_timeout_secs: DEFAULT_STARTUP_TIMEOUT_SECS,
            heartbeat_interval_secs: DEFAULT_HEARTBEAT_INTERVAL_SECS,
            config: HashMap::new(),
        }
    }

    /// Builder method to set enabled status.
    #[must_use]
    pub const fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Builder method to set `auto_restart`.
    #[must_use]
    pub const fn with_auto_restart(mut self, auto_restart: bool) -> Self {
        self.auto_restart = auto_restart;
        self
    }

    /// Builder method to set startup timeout.
    #[must_use]
    pub const fn with_startup_timeout(mut self, secs: u64) -> Self {
        self.startup_timeout_secs = secs;
        self
    }

    /// Builder method to set heartbeat interval.
    #[must_use]
    pub const fn with_heartbeat_interval(mut self, secs: u64) -> Self {
        self.heartbeat_interval_secs = secs;
        self
    }

    /// Builder method to add config value.
    #[must_use]
    pub fn with_config(mut self, key: impl Into<String>, value: serde_json::Value) -> Self {
        self.config.insert(key.into(), value);
        self
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::str_to_string,
    clippy::indexing_slicing
)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn sample_config_json() -> &'static str {
        r#"{
            "collectors": [
                {
                    "id": "procmond",
                    "collector_type": "process-monitor",
                    "binary_path": "/usr/bin/procmond",
                    "enabled": true,
                    "auto_restart": true,
                    "startup_timeout_secs": 60,
                    "heartbeat_interval_secs": 30,
                    "config": {
                        "collection_interval_secs": 30,
                        "enhanced_metadata": true,
                        "compute_hashes": false
                    }
                }
            ]
        }"#
    }

    #[test]
    fn test_parse_valid_config() {
        let config: CollectorsConfig = serde_json::from_str(sample_config_json()).unwrap();

        assert_eq!(config.collectors.len(), 1);
        let procmond = &config.collectors[0];
        assert_eq!(procmond.id, "procmond");
        assert_eq!(procmond.collector_type, "process-monitor");
        assert_eq!(procmond.binary_path, PathBuf::from("/usr/bin/procmond"));
        assert!(procmond.enabled);
        assert!(procmond.auto_restart);
        assert_eq!(procmond.startup_timeout_secs, 60);
        assert_eq!(procmond.heartbeat_interval_secs, 30);

        // Check nested config
        assert_eq!(
            procmond.config.get("collection_interval_secs"),
            Some(&serde_json::Value::Number(30.into()))
        );
        assert_eq!(
            procmond.config.get("enhanced_metadata"),
            Some(&serde_json::Value::Bool(true))
        );
    }

    #[test]
    fn test_default_values() {
        let json = r#"{
            "collectors": [
                {
                    "id": "test",
                    "collector_type": "test-type",
                    "binary_path": "/usr/bin/test"
                }
            ]
        }"#;

        let config: CollectorsConfig = serde_json::from_str(json).unwrap();
        let collector = &config.collectors[0];

        assert!(collector.enabled); // default true
        assert!(!collector.auto_restart); // default false
        assert_eq!(collector.startup_timeout_secs, DEFAULT_STARTUP_TIMEOUT_SECS);
        assert_eq!(
            collector.heartbeat_interval_secs,
            DEFAULT_HEARTBEAT_INTERVAL_SECS
        );
        assert!(collector.config.is_empty());
    }

    #[test]
    fn test_empty_config() {
        let json = r#"{"collectors": []}"#;
        let config: CollectorsConfig = serde_json::from_str(json).unwrap();

        assert_eq!(
            config.collectors,
            Vec::<crate::collector_config::CollectorEntry>::new()
        );
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_validation_duplicate_id() {
        // Use enabled: false to skip binary path validation (which would fail on Windows
        // since /bin/test doesn't exist there, but does on Unix as the test command)
        let json = r#"{
            "collectors": [
                {"id": "test", "collector_type": "t1", "binary_path": "/bin/test", "enabled": false},
                {"id": "test", "collector_type": "t2", "binary_path": "/bin/test2", "enabled": false}
            ]
        }"#;

        let config: CollectorsConfig = serde_json::from_str(json).unwrap();
        let result = config.validate();

        assert!(matches!(
            result,
            Err(CollectorConfigError::DuplicateCollectorId { id }) if id == "test"
        ));
    }

    #[test]
    fn test_validation_empty_id() {
        let json = r#"{
            "collectors": [
                {"id": "", "collector_type": "test", "binary_path": "/bin/test"}
            ]
        }"#;

        let config: CollectorsConfig = serde_json::from_str(json).unwrap();
        let result = config.validate();

        assert!(matches!(
            result,
            Err(CollectorConfigError::ValidationError { message }) if message.contains("collector ID cannot be empty")
        ));
    }

    #[test]
    fn test_validation_empty_type() {
        let json = r#"{
            "collectors": [
                {"id": "test", "collector_type": "", "binary_path": "/bin/test"}
            ]
        }"#;

        let config: CollectorsConfig = serde_json::from_str(json).unwrap();
        let result = config.validate();

        assert!(matches!(
            result,
            Err(CollectorConfigError::ValidationError { message }) if message.contains("type cannot be empty")
        ));
    }

    #[test]
    fn test_validation_zero_timeout() {
        // Use enabled: false to skip binary path validation (which would fail on Windows)
        let json = r#"{
            "collectors": [
                {"id": "test", "collector_type": "test", "binary_path": "/bin/test", "startup_timeout_secs": 0, "enabled": false}
            ]
        }"#;

        let config: CollectorsConfig = serde_json::from_str(json).unwrap();
        let result = config.validate();

        assert!(matches!(
            result,
            Err(CollectorConfigError::ValidationError { message }) if message.contains("startup_timeout_secs")
        ));
    }

    #[test]
    fn test_validation_zero_heartbeat_interval() {
        let json = r#"{
            "collectors": [
                {"id": "test", "collector_type": "test", "binary_path": "/bin/test", "heartbeat_interval_secs": 0, "enabled": false}
            ]
        }"#;

        let config: CollectorsConfig = serde_json::from_str(json).unwrap();

        assert!(matches!(
            config.validate(),
            Err(CollectorConfigError::ValidationError { message }) if message.contains("heartbeat_interval_secs")
        ));
    }

    #[test]
    fn test_enabled_collectors_filter() {
        let json = r#"{
            "collectors": [
                {"id": "enabled1", "collector_type": "t", "binary_path": "/bin/e1", "enabled": true},
                {"id": "disabled", "collector_type": "t", "binary_path": "/bin/d", "enabled": false},
                {"id": "enabled2", "collector_type": "t", "binary_path": "/bin/e2", "enabled": true}
            ]
        }"#;

        let config: CollectorsConfig = serde_json::from_str(json).unwrap();

        assert_eq!(config.enabled_count(), 2);

        let enabled_ids: Vec<&str> = config.enabled_collector_ids();
        assert_eq!(enabled_ids, vec!["enabled1", "enabled2"]);
    }

    #[test]
    fn test_get_collector() {
        let json = r#"{
            "collectors": [
                {"id": "a", "collector_type": "t1", "binary_path": "/bin/a"},
                {"id": "b", "collector_type": "t2", "binary_path": "/bin/b"}
            ]
        }"#;

        let config: CollectorsConfig = serde_json::from_str(json).unwrap();

        assert!(config.get_collector("a").is_some());
        assert!(config.get_collector("b").is_some());
        assert!(config.get_collector("c").is_none());
    }

    #[test]
    fn test_collector_entry_builder() {
        let entry = CollectorEntry::new("test-id", "test-type", "/usr/bin/test")
            .with_enabled(false)
            .with_auto_restart(true)
            .with_startup_timeout(120)
            .with_heartbeat_interval(15)
            .with_config("key1", serde_json::Value::Bool(true));

        assert_eq!(entry.id, "test-id");
        assert_eq!(entry.collector_type, "test-type");
        assert_eq!(entry.binary_path, PathBuf::from("/usr/bin/test"));
        assert!(!entry.enabled);
        assert!(entry.auto_restart);
        assert_eq!(entry.startup_timeout_secs, 120);
        assert_eq!(entry.heartbeat_interval_secs, 15);
        assert_eq!(
            entry.config.get("key1"),
            Some(&serde_json::Value::Bool(true))
        );
    }

    #[test]
    fn test_load_from_file() {
        let mut temp_file = NamedTempFile::new().unwrap();

        // Write a config with a disabled collector (so binary validation is skipped)
        let json = r#"{
            "collectors": [
                {"id": "test", "collector_type": "test", "binary_path": "/nonexistent", "enabled": false}
            ]
        }"#;
        temp_file.write_all(json.as_bytes()).unwrap();

        let config = CollectorsConfig::load_from_file(temp_file.path()).unwrap();
        assert_eq!(config.collectors.len(), 1);
        assert_eq!(config.collectors[0].id, "test");
    }

    #[test]
    fn test_load_file_not_found() {
        let result = CollectorsConfig::load_from_file(Path::new("/nonexistent/config.json"));
        assert!(matches!(
            result,
            Err(CollectorConfigError::FileNotFound { .. })
        ));
    }

    fn config_file(json: &str) -> NamedTempFile {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(json.as_bytes()).unwrap();
        file
    }

    #[test]
    fn test_load_optional_returns_empty_config_when_file_is_missing() {
        let dir = tempfile::tempdir().unwrap();

        let config = CollectorsConfig::load_optional(&dir.path().join("collectors.json")).unwrap();

        assert_eq!(config, CollectorsConfig::default());
    }

    #[test]
    fn test_load_optional_returns_the_loaded_collectors() {
        let file = config_file(
            r#"{"collectors": [
                {"id": "a", "collector_type": "t", "binary_path": "/x", "enabled": false}
            ]}"#,
        );

        let config = CollectorsConfig::load_optional(file.path()).unwrap();

        assert_eq!(config.collectors.len(), 1);
        assert_eq!(config.collectors[0].id, "a");
    }

    #[test]
    fn test_load_optional_refuses_invalid_json() {
        let file = config_file("{ not json");

        let result = CollectorsConfig::load_optional(file.path());

        assert!(matches!(result, Err(CollectorConfigError::ParseError(_))));
    }

    #[test]
    fn test_load_optional_refuses_duplicate_ids() {
        let file = config_file(
            r#"{"collectors": [
                {"id": "a", "collector_type": "t", "binary_path": "/x", "enabled": false},
                {"id": "a", "collector_type": "t", "binary_path": "/x", "enabled": false}
            ]}"#,
        );

        let result = CollectorsConfig::load_optional(file.path());

        assert!(matches!(
            result,
            Err(CollectorConfigError::DuplicateCollectorId { .. })
        ));
    }

    #[test]
    fn test_load_optional_refuses_zero_startup_timeout() {
        let file = config_file(
            r#"{"collectors": [
                {"id": "a", "collector_type": "t", "binary_path": "/x", "enabled": false,
                 "startup_timeout_secs": 0}
            ]}"#,
        );

        let result = CollectorsConfig::load_optional(file.path());

        assert!(matches!(
            result,
            Err(CollectorConfigError::ValidationError { message }) if message.contains("startup_timeout_secs")
        ));
    }

    // Only the variant is asserted: the I/O error kind for reading a directory differs by OS.
    #[test]
    fn test_load_optional_refuses_a_directory() {
        let dir = tempfile::tempdir().unwrap();

        let result = CollectorsConfig::load_optional(dir.path());

        assert!(matches!(result, Err(CollectorConfigError::IoError(_))));
    }

    // A path beneath a regular file fails with ENOTDIR, which `Path::exists` reports as absent.
    #[cfg(unix)]
    #[test]
    fn test_unreachable_config_is_not_treated_as_missing() {
        let file = config_file("{}");

        let result = CollectorsConfig::load_optional(&file.path().join("collectors.json"));

        assert!(matches!(
            result,
            Err(CollectorConfigError::IoError(e)) if e.kind() == std::io::ErrorKind::NotADirectory
        ));
    }

    // The link exists, so its missing target is a broken deployment, not an absent file.
    #[cfg(unix)]
    #[test]
    fn test_dangling_symlink_config_is_not_treated_as_missing() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("collectors.json");
        std::os::unix::fs::symlink(dir.path().join("gone.json"), &link).unwrap();

        let result = CollectorsConfig::load_optional(&link);

        assert!(matches!(result, Err(CollectorConfigError::IoError(_))));
    }

    #[test]
    fn test_default_config() {
        let config = CollectorsConfig::default();
        assert_eq!(
            config.collectors,
            Vec::<crate::collector_config::CollectorEntry>::new()
        );
    }

    #[test]
    fn test_serialization_roundtrip() {
        let original = CollectorsConfig {
            collectors: vec![
                CollectorEntry::new("test", "test-type", "/bin/test")
                    .with_auto_restart(true)
                    .with_config("setting", serde_json::json!(42)),
            ],
        };

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: CollectorsConfig = serde_json::from_str(&json).unwrap();

        assert_eq!(original, deserialized);
    }

    fn enabled_collector_at(path: &Path) -> CollectorsConfig {
        CollectorsConfig {
            collectors: vec![CollectorEntry::new("probe", "test", path)],
        }
    }

    #[test]
    fn test_unknown_top_level_key_is_a_parse_error() {
        let result = serde_json::from_str::<CollectorsConfig>(r#"{"colectors": []}"#);

        assert!(result.unwrap_err().to_string().contains("unknown field"));
    }

    #[test]
    fn test_unknown_entry_key_is_a_parse_error() {
        let json = r#"{
            "collectors": [
                {"id": "test", "collector_type": "test", "binary_path": "/bin/test", "enabeld": false}
            ]
        }"#;

        let result = serde_json::from_str::<CollectorsConfig>(json);

        assert!(result.unwrap_err().to_string().contains("unknown field"));
    }

    #[test]
    fn test_entry_config_map_accepts_arbitrary_keys() {
        let json = r#"{
            "collectors": [
                {"id": "test", "collector_type": "test", "binary_path": "/bin/test", "config": {"anything": 1}}
            ]
        }"#;

        let config: CollectorsConfig = serde_json::from_str(json).unwrap();

        assert_eq!(
            config.collectors[0].config.get("anything"),
            Some(&serde_json::json!(1))
        );
    }

    // Positive control: the test binary itself is a regular executable file.
    #[test]
    fn test_executable_binary_passes_validation() {
        let exe = std::env::current_exe().unwrap();

        assert!(enabled_collector_at(&exe).validate().is_ok());
    }

    #[test]
    fn test_missing_binary_error_names_collector_and_path() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-such-binary");

        let err = enabled_collector_at(&missing).validate().unwrap_err();

        assert!(matches!(err, CollectorConfigError::BinaryNotFound { .. }));
        let message = err.to_string();
        assert!(message.contains("probe"), "{message}");
        assert!(message.contains("no-such-binary"), "{message}");
    }

    #[test]
    fn test_missing_binary_is_ignored_for_disabled_collector() {
        let dir = tempfile::tempdir().unwrap();
        let config = CollectorsConfig {
            collectors: vec![
                CollectorEntry::new("probe", "test", dir.path().join("no-such-binary"))
                    .with_enabled(false),
            ],
        };

        assert!(config.validate().is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn test_non_executable_binary_fails_validation() {
        use std::os::unix::fs::PermissionsExt;

        let file = NamedTempFile::new().unwrap();
        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o644)).unwrap();

        let err = enabled_collector_at(file.path()).validate().unwrap_err();

        assert!(matches!(
            err,
            CollectorConfigError::BinaryNotExecutable { .. }
        ));
        assert!(err.to_string().contains("probe"), "{err}");
    }

    #[test]
    fn test_directory_as_binary_fails_validation() {
        let dir = tempfile::tempdir().unwrap();

        let err = enabled_collector_at(dir.path()).validate().unwrap_err();

        assert!(matches!(
            err,
            CollectorConfigError::BinaryNotExecutable { .. }
        ));
    }

    // A path beneath a regular file fails to stat with ENOTDIR, not ENOENT.
    #[cfg(unix)]
    #[test]
    fn test_unexaminable_binary_is_not_reported_as_missing() {
        let file = NamedTempFile::new().unwrap();
        let beneath_a_file = file.path().join("binary");

        let err = enabled_collector_at(&beneath_a_file)
            .validate()
            .unwrap_err();

        assert!(matches!(
            &err,
            CollectorConfigError::BinaryUnreadable { source, .. }
                if source.kind() == std::io::ErrorKind::NotADirectory
        ));
        assert!(err.to_string().contains("probe"), "{err}");
    }
}
