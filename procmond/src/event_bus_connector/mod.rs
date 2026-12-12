//! EventBus connector for reliable event delivery with WAL integration.
//!
//! This module provides the [`EventBusConnector`] component that integrates the
//! Write-Ahead Log (WAL) with the daemoneye-eventbus for reliable, crash-recoverable
//! event delivery from procmond to daemoneye-agent.
//!
//! # Overview
//!
//! The connector implements a durable publishing pattern:
//! 1. Events are first written to the WAL for durability
//! 2. If connected, events are published to the broker
//! 3. On successful publish, WAL entries are marked as published
//! 4. If disconnected, events are buffered in memory (up to 10MB)
//! 5. On reconnection, WAL is replayed to recover unpublished events
//!
//! # Connection Configuration
//!
//! The connector reads the broker socket path from the `DAEMONEYE_BROKER_SOCKET`
//! environment variable. If not set, connection attempts will fail with
//! [`EventBusConnectorError::EnvNotSet`].
//!
//! # Topic Mapping
//!
//! Process events are published to topic hierarchy under `events.process`:
//! - [`ProcessEventType::Start`] -> `events.process.start`
//! - [`ProcessEventType::Stop`] -> `events.process.stop`
//! - [`ProcessEventType::Modify`] -> `events.process.modify`
//!
//! # Examples
//!
//! ```rust,no_run
//! use procmond::event_bus_connector::{EventBusConnector, ProcessEventType};
//! use collector_core::event::ProcessEvent;
//! use std::path::PathBuf;
//! use std::time::SystemTime;
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! // Create connector with WAL directory
//! let mut connector = EventBusConnector::new(PathBuf::from("/var/lib/procmond/wal")).await?;
//!
//! // Connect to broker
//! connector.connect().await?;
//!
//! // Publish a process start event
//! let event = ProcessEvent {
//!     pid: 1234,
//!     ppid: Some(1),
//!     name: "example".to_string(),
//!     executable_path: Some("/usr/bin/example".to_string()),
//!     command_line: vec!["example".to_string(), "--flag".to_string()],
//!     start_time: Some(SystemTime::now()),
//!     cpu_usage: None,
//!     memory_usage: None,
//!     executable_hash: None,
//!     hash_algorithm: None,
//!     user_id: Some("1000".to_string()),
//!     accessible: true,
//!     file_exists: true,
//!     timestamp: SystemTime::now(),
//!     platform_metadata: None,
//! };
//!
//! let sequence = connector.publish(event, ProcessEventType::Start).await?;
//! println!("Published event with sequence: {}", sequence);
//!
//! // Graceful shutdown
//! connector.shutdown().await?;
//! # Ok(())
//! # }
//! ```

mod buffered_event;
mod error;
mod signal;

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::str_to_string,
    clippy::arithmetic_side_effects,
    clippy::wildcard_enum_match_arm,
    clippy::equatable_if_let,
    clippy::integer_division,
    clippy::as_conversions,
    clippy::uninlined_format_args,
    clippy::collapsible_if,
    clippy::significant_drop_in_scrutinee,
    clippy::redundant_clone,
    clippy::pattern_type_mismatch,
    clippy::needless_pass_by_value,
    clippy::let_underscore_must_use,
    clippy::semicolon_outside_block,
    clippy::manual_string_new
)]
mod tests;

pub use error::{EventBusConnectorError, EventBusConnectorResult};
pub use signal::{BackpressureSignal, ProcessEventType};

use buffered_event::BufferedEvent;

use crate::audit_writer::projection::projection;
use crate::wal::WriteAheadLog;
use collector_core::event::ProcessEvent;
use daemoneye_eventbus::{
    ClientConfig, CollectionEvent as EventBusCollectionEvent, EventBusClient,
    ProcessEvent as EventBusProcessEvent, SocketConfig,
};
use daemoneye_lib::audit::merkle::Hash;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};

/// Environment variable name for broker socket path.
const BROKER_SOCKET_ENV: &str = "DAEMONEYE_BROKER_SOCKET";

/// Maximum buffer size in bytes (10MB).
const MAX_BUFFER_SIZE: usize = 10 * 1024 * 1024;

/// Default Windows named pipe name.
const DEFAULT_WINDOWS_PIPE: &str = r"\\.\pipe\DaemonEye-broker";

/// One event written to the WAL, and how its hand-off to the broker went.
#[derive(Debug)]
#[non_exhaustive]
pub struct Published {
    /// The WAL sequence assigned to the event.
    pub sequence: u64,
    /// The event's audit leaf, over its sanitised form.
    pub leaf: Hash,
    /// `Err` when the event could be neither sent nor buffered; it is still in the WAL.
    pub delivery: EventBusConnectorResult<()>,
}

/// Connector for publishing events to daemoneye-agent's broker with WAL-backed durability.
///
/// The `EventBusConnector` provides reliable event delivery by integrating the
/// Write-Ahead Log for persistence with the EventBus client for network transport.
/// Events are guaranteed to be delivered at least once, even across process restarts.
///
/// # Architecture
///
/// ```text
/// ProcessEvent -> WAL (disk) -> EventBusClient -> Broker
///                    |              ^
///                    |              |
///                    v              |
///               BufferedEvent ------+
///                 (memory)      (reconnect)
/// ```
///
/// # Thread Safety
///
/// This struct is designed for single-threaded async usage. The WAL uses internal
/// mutexes for thread safety, but the EventBusClient and buffer are not thread-safe.
pub struct EventBusConnector {
    /// Write-ahead log for event persistence.
    wal: WriteAheadLog,

    /// EventBus client for broker communication (None when disconnected).
    ///
    /// Wrapped in `Arc` so callers holding the connector behind a `RwLock` can
    /// clone the client handle out of a brief read-lock acquisition and do
    /// async work (subscribe, publish) without holding the lock across `.await`.
    /// See [`client_arc`](Self::client_arc).
    client: Option<Arc<EventBusClient>>,

    /// In-memory buffer for events when disconnected.
    buffer: VecDeque<BufferedEvent>,

    /// Current total size of buffered events in bytes.
    buffer_size_bytes: usize,

    /// Maximum buffer size in bytes (10MB).
    max_buffer_size: usize,

    /// Whether currently connected to the broker.
    connected: bool,

    /// Channel for sending backpressure signals.
    backpressure_tx: mpsc::Sender<BackpressureSignal>,

    /// Template receiver for backpressure signals (taken once).
    backpressure_rx_template: Option<mpsc::Receiver<BackpressureSignal>>,

    /// Client ID for identification with the broker.
    client_id: String,

    /// Socket configuration for reconnection.
    socket_config: Option<SocketConfig>,

    /// Number of consecutive reconnection failures.
    reconnect_attempts: u32,

    /// Last reconnection attempt time (for backoff).
    last_reconnect_attempt: Option<std::time::Instant>,
}

impl EventBusConnector {
    /// Create a new EventBusConnector with WAL at the specified directory.
    ///
    /// This creates the WAL directory if it doesn't exist and initializes
    /// the connector in a disconnected state. Call [`connect()`](Self::connect)
    /// to establish connection to the broker.
    ///
    /// # Arguments
    ///
    /// * `wal_dir` - Directory path for WAL files
    ///
    /// # Returns
    ///
    /// A new `EventBusConnector` instance ready for connection
    ///
    /// # Errors
    ///
    /// Returns `EventBusConnectorError::Wal` if WAL initialization fails
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use procmond::event_bus_connector::EventBusConnector;
    /// use std::path::PathBuf;
    ///
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let connector = EventBusConnector::new(PathBuf::from("/var/lib/procmond/wal")).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn new(wal_dir: PathBuf) -> EventBusConnectorResult<Self> {
        info!(wal_dir = ?wal_dir, "Initializing EventBusConnector");

        let wal = WriteAheadLog::new(wal_dir).await?;

        // Create backpressure channel with small buffer for signals
        let (backpressure_tx, backpressure_rx) = mpsc::channel(16);

        // Generate unique client ID
        let client_id = format!("procmond-{}", uuid::Uuid::new_v4());

        Ok(Self {
            wal,
            client: None,
            buffer: VecDeque::new(),
            buffer_size_bytes: 0,
            max_buffer_size: MAX_BUFFER_SIZE,
            connected: false,
            backpressure_tx,
            backpressure_rx_template: Some(backpressure_rx),
            client_id,
            socket_config: None,
            reconnect_attempts: 0,
            last_reconnect_attempt: None,
        })
    }

    /// Connect to the daemoneye-agent broker.
    ///
    /// Reads the broker socket path from the `DAEMONEYE_BROKER_SOCKET` environment
    /// variable and establishes a connection. If already connected, this is a no-op.
    ///
    /// After successful connection, any events in the WAL that were not yet published
    /// should be replayed using [`replay_wal()`](Self::replay_wal).
    ///
    /// # Errors
    ///
    /// - `EventBusConnectorError::EnvNotSet` if `DAEMONEYE_BROKER_SOCKET` is not set
    /// - `EventBusConnectorError::Connection` if connection to broker fails
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use procmond::event_bus_connector::EventBusConnector;
    /// use std::path::PathBuf;
    ///
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// // SAFETY: Single-threaded example before any concurrent operations
    /// unsafe { std::env::set_var("DAEMONEYE_BROKER_SOCKET", "/tmp/daemoneye-broker.sock") };
    /// let mut connector = EventBusConnector::new(PathBuf::from("/tmp/wal")).await?;
    /// connector.connect().await?;
    /// assert!(connector.is_connected());
    /// # Ok(())
    /// # }
    /// ```
    pub async fn connect(&mut self) -> EventBusConnectorResult<()> {
        if self.connected {
            debug!("Already connected to broker");
            return Ok(());
        }

        // Get socket path from environment
        let socket_path = std::env::var(BROKER_SOCKET_ENV)
            .map_err(|e| EventBusConnectorError::EnvNotSet(format!("{BROKER_SOCKET_ENV}: {e}")))?;

        info!(socket_path = %socket_path, client_id = %self.client_id, "Connecting to broker");

        // Create socket configuration
        let socket_config = SocketConfig {
            unix_path: socket_path.clone(),
            windows_pipe: DEFAULT_WINDOWS_PIPE.to_owned(),
            connection_limit: 1,
            #[cfg(target_os = "freebsd")]
            freebsd_path: None,
            auth_token: None,
            per_client_byte_limit: MAX_BUFFER_SIZE,
            rate_limit_config: None,
            correlation_config: None,
        };

        // Store config for potential reconnection
        self.socket_config = Some(socket_config.clone());

        // Create client configuration with reasonable defaults for procmond
        let client_config = ClientConfig {
            max_reconnect_attempts: 5,
            connection_timeout: std::time::Duration::from_secs(10),
            health_check_interval: std::time::Duration::from_secs(30),
            health_check_timeout: std::time::Duration::from_secs(5),
            ..ClientConfig::default()
        };

        // Attempt to connect
        let client = Arc::new(
            EventBusClient::new(self.client_id.clone(), socket_config, client_config)
                .await
                .map_err(|e| EventBusConnectorError::Connection(e.to_string()))?,
        );

        self.client = Some(client);
        self.connected = true;
        self.reconnect_attempts = 0;
        self.last_reconnect_attempt = None;

        info!(client_id = %self.client_id, "Connected to broker successfully");

        Ok(())
    }

    /// Attempt to reconnect to the broker with exponential backoff.
    ///
    /// This method is called automatically when publishing detects a disconnection.
    /// It uses exponential backoff to avoid overwhelming the broker during outages.
    ///
    /// # Returns
    ///
    /// - `Ok(true)` if reconnection succeeded
    /// - `Ok(false)` if reconnection was skipped due to backoff
    /// - `Err` if reconnection was attempted but failed
    ///
    /// # Backoff Strategy
    ///
    /// - Initial delay: 100ms
    /// - Maximum delay: 30 seconds
    /// - Multiplier: 2x per attempt
    /// - Jitter: ±10%
    async fn try_reconnect(&mut self) -> EventBusConnectorResult<bool> {
        const MIN_BACKOFF_MS: u64 = 100;
        const MAX_BACKOFF_MS: u64 = 30_000;
        const BACKOFF_MULTIPLIER: u32 = 2;

        // Check if we have socket config (required for reconnection)
        if self.socket_config.is_none() {
            debug!("Cannot reconnect: no socket config stored");
            return Ok(false);
        }

        // Calculate backoff delay
        let base_delay_ms = MIN_BACKOFF_MS.saturating_mul(
            BACKOFF_MULTIPLIER
                .saturating_pow(self.reconnect_attempts)
                .into(),
        );
        let delay_ms = base_delay_ms.min(MAX_BACKOFF_MS);

        // Check if enough time has passed since last attempt
        if let Some(last_attempt) = self.last_reconnect_attempt {
            let elapsed = last_attempt.elapsed();
            if elapsed.as_millis() < u128::from(delay_ms) {
                // Safe: elapsed_ms is capped at delay_ms which fits in u64
                let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
                debug!(
                    delay_remaining_ms = delay_ms.saturating_sub(elapsed_ms),
                    "Reconnection skipped due to backoff"
                );
                return Ok(false);
            }
        }

        // Update attempt tracking
        self.last_reconnect_attempt = Some(std::time::Instant::now());
        self.reconnect_attempts = self.reconnect_attempts.saturating_add(1);

        info!(
            attempt = self.reconnect_attempts,
            delay_ms = delay_ms,
            "Attempting reconnection to broker"
        );

        // Attempt reconnection using stored config
        // Safe: we checked socket_config.is_none() above and returned early
        let Some(socket_config) = self.socket_config.clone() else {
            // Should never reach here due to early return above
            return Ok(false);
        };
        let client_config = ClientConfig {
            max_reconnect_attempts: 5,
            connection_timeout: std::time::Duration::from_secs(10),
            health_check_interval: std::time::Duration::from_secs(30),
            health_check_timeout: std::time::Duration::from_secs(5),
            ..ClientConfig::default()
        };

        match EventBusClient::new(self.client_id.clone(), socket_config, client_config).await {
            Ok(client) => {
                self.client = Some(Arc::new(client));
                self.connected = true;
                self.reconnect_attempts = 0;
                self.last_reconnect_attempt = None;

                info!(client_id = %self.client_id, "Reconnected to broker successfully");

                // Replay WAL after reconnection
                if let Err(e) = self.replay_wal().await {
                    warn!(error = %e, "Failed to replay WAL after reconnection");
                }

                Ok(true)
            }
            Err(e) => {
                warn!(
                    attempt = self.reconnect_attempts,
                    error = %e,
                    "Reconnection attempt failed"
                );
                Err(EventBusConnectorError::Connection(format!(
                    "Reconnection failed (attempt {}): {}",
                    self.reconnect_attempts, e
                )))
            }
        }
    }

    /// Publish a process event with durability guarantees.
    ///
    /// This method implements the following flow:
    /// 1. Write event to WAL (durability guarantee)
    /// 2. If connected: publish to broker via EventBusClient
    ///    - On success: mark WAL entry as published
    /// 3. If disconnected: add to in-memory buffer
    /// 4. Check buffer level for backpressure signals
    ///
    /// # Arguments
    ///
    /// * `event` - Process event to publish
    /// * `event_type` - Type of event for topic routing
    ///
    /// # Returns
    ///
    /// The WAL sequence number assigned to this event
    ///
    /// # Errors
    ///
    /// - `EventBusConnectorError::Wal` if WAL write fails
    /// - `EventBusConnectorError::BufferOverflow` if disconnected and buffer is full
    /// - `EventBusConnectorError::EventBus` if publish fails (event is still buffered)
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use procmond::event_bus_connector::{EventBusConnector, ProcessEventType};
    /// use collector_core::event::ProcessEvent;
    /// use std::path::PathBuf;
    /// use std::time::SystemTime;
    ///
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let mut connector = EventBusConnector::new(PathBuf::from("/tmp/wal")).await?;
    /// connector.connect().await?;
    ///
    /// let event = ProcessEvent {
    ///     pid: 1234,
    ///     ppid: None,
    ///     name: "test".to_string(),
    ///     executable_path: None,
    ///     command_line: vec![],
    ///     start_time: None,
    ///     cpu_usage: None,
    ///     memory_usage: None,
    ///     executable_hash: None,
    ///     hash_algorithm: None,
    ///     user_id: None,
    ///     accessible: true,
    ///     file_exists: true,
    ///     timestamp: SystemTime::now(),
    ///     platform_metadata: None,
    /// };
    ///
    /// let sequence = connector.publish(event, ProcessEventType::Start).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn publish(
        &mut self,
        event: ProcessEvent,
        event_type: ProcessEventType,
    ) -> EventBusConnectorResult<u64> {
        let published = self.publish_hashed(event, event_type).await?;
        published.delivery?;
        Ok(published.sequence)
    }

    /// [`Self::publish`], also returning the audit leaf of the event as it was written to the
    /// WAL. The outer error means nothing was written; `delivery` reports the hand-off after it.
    ///
    /// # Errors
    ///
    /// Returns an error if the WAL write fails.
    pub async fn publish_hashed(
        &mut self,
        event: ProcessEvent,
        event_type: ProcessEventType,
    ) -> EventBusConnectorResult<Published> {
        let topic = event_type.topic().to_owned();
        let event_type_str = event_type.to_type_string().to_owned();

        // Sanitize command-line arguments before publishing or persisting to WAL
        let sanitized_event = Self::sanitize_event(event);

        // Step 1: Write to WAL for durability (with event type for replay)
        let sequence = self
            .wal
            .write_with_type(sanitized_event.clone(), event_type_str)
            .await?;

        debug!(
            sequence = sequence,
            topic = %topic,
            pid = sanitized_event.pid,
            "Event written to WAL"
        );

        // Step 2: Ensure connected (attempt reconnection if needed)
        if !self.connected
            && let Err(e) = self.try_reconnect().await
        {
            debug!(
                error = %e,
                "Reconnection attempt failed, will buffer event"
            );
        }

        let leaf = projection(sequence, &sanitized_event, event_type.audit_type()).leaf();

        // Step 3: Try to publish or buffer
        let delivery = if self.connected {
            self.try_publish_or_buffer(sequence, sanitized_event, topic)
                .await
        } else {
            self.buffer_event(sequence, sanitized_event, topic)
        };

        Ok(Published {
            sequence,
            leaf,
            delivery,
        })
    }

    /// Raises the WAL's next sequence to at least `min_next`.
    pub fn raise_sequence_floor(&self, min_next: u64) {
        self.wal.raise_sequence_floor(min_next);
    }

    /// Keeps WAL files until the audit ledger is past them; see
    /// [`WriteAheadLog::set_ledger_committed`].
    pub async fn set_ledger_committed(&self, sequence: u64) {
        if let Err(e) = self.wal.set_ledger_committed(sequence).await {
            warn!(sequence, error = %e, "WAL cleanup failed after updating the ledger retention bound");
        }
    }

    /// WAL files quarantined since the last call; see [`WriteAheadLog::take_quarantined`].
    pub fn take_quarantined_wal_files(&self) -> u64 {
        self.wal.take_quarantined()
    }

    /// Every entry the WAL still holds, in sequence order, sanitised as delivery sanitises it.
    ///
    /// An entry written before a sanitiser rule existed still holds what that rule hides. Replay
    /// and ledger recovery both read through here, so the agent receives what the ledger hashes.
    ///
    /// # Errors
    ///
    /// Returns an error if a WAL file cannot be read.
    pub async fn wal_entries(&self) -> EventBusConnectorResult<Vec<crate::wal::WalEntry>> {
        let entries = self.wal.replay_entries().await?;
        Ok(entries
            .into_iter()
            .map(|mut entry| {
                entry.event = Self::sanitize_event(entry.event);
                entry
            })
            .collect())
    }

    /// Attempt to publish an event to the broker, buffering on failure.
    ///
    /// If publish succeeds, marks the event as published in WAL.
    /// If publish fails, disconnects and buffers the event.
    async fn try_publish_or_buffer(
        &mut self,
        sequence: u64,
        event: ProcessEvent,
        topic: String,
    ) -> EventBusConnectorResult<()> {
        match self.publish_to_broker(&event, &topic, sequence).await {
            Ok(()) => {
                // Successfully published - mark as published in WAL
                self.mark_published_with_warning(sequence).await;
                Ok(())
            }
            Err(e) => {
                // Publish failed - disconnect and buffer
                warn!(
                    sequence = sequence,
                    error = %e,
                    "Failed to publish event, buffering"
                );
                self.connected = false;
                self.buffer_event(sequence, event, topic)
            }
        }
    }

    /// Mark an event as published in WAL, logging warnings on failure.
    ///
    /// Failures are non-fatal since WAL cleanup will happen eventually.
    async fn mark_published_with_warning(&self, sequence: u64) {
        if let Err(e) = self.wal.mark_published(sequence).await {
            warn!(
                sequence = sequence,
                error = %e,
                "Failed to mark event as published in WAL"
            );
        }
    }

    /// Sanitize a process event by redacting sensitive command-line arguments.
    ///
    /// Sanitizes each argument individually to preserve argument boundaries
    /// (e.g., quoted args and paths with spaces). Flags like `--password` or
    /// `--token` cause the *next* argument to be redacted, and the same flags
    /// given as `--flag=value` keep the flag and lose the value. Also redacts
    /// executable paths pointing to sensitive directories.
    fn sanitize_event(mut event: ProcessEvent) -> ProcessEvent {
        if !event.command_line.is_empty() {
            let mut sanitized_args = Vec::with_capacity(event.command_line.len());
            let mut redact_next = false;
            for arg in &event.command_line {
                if redact_next {
                    sanitized_args.push("[REDACTED]".to_owned());
                    redact_next = false;
                } else if crate::security::is_sensitive_flag(arg) {
                    sanitized_args.push(arg.clone());
                    redact_next = true;
                } else if let Some((flag, _value)) = arg.split_once('=')
                    && crate::security::is_sensitive_flag(flag)
                {
                    sanitized_args.push(format!("{flag}=[REDACTED]"));
                } else {
                    sanitized_args.push(arg.clone());
                }
            }
            event.command_line = sanitized_args;
        }
        if let Some(ref path) = event.executable_path {
            let sanitized = crate::security::sanitize_file_path(path);
            if sanitized != *path {
                event.executable_path = Some(sanitized);
            }
        }
        event
    }

    /// Take ownership of the backpressure signal receiver.
    ///
    /// This can only be called once. Subsequent calls return `None`.
    /// The receiver should be monitored by upstream producers to implement
    /// backpressure handling.
    ///
    /// # Returns
    ///
    /// The backpressure signal receiver, or `None` if already taken
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use procmond::event_bus_connector::{EventBusConnector, BackpressureSignal};
    /// use std::path::PathBuf;
    ///
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let mut connector = EventBusConnector::new(PathBuf::from("/tmp/wal")).await?;
    /// let mut bp_rx = connector.take_backpressure_receiver()
    ///     .expect("First call should succeed");
    ///
    /// // Monitor in a separate task
    /// tokio::spawn(async move {
    ///     while let Some(signal) = bp_rx.recv().await {
    ///         match signal {
    ///             BackpressureSignal::Activated => println!("Slow down!"),
    ///             BackpressureSignal::Released => println!("Resume normal rate"),
    ///             _ => {} // Handle future variants
    ///         }
    ///     }
    /// });
    ///
    /// // Second call returns None
    /// assert!(connector.take_backpressure_receiver().is_none());
    /// # Ok(())
    /// # }
    /// ```
    #[allow(clippy::missing_const_for_fn)] // take() is not const
    pub fn take_backpressure_receiver(&mut self) -> Option<mpsc::Receiver<BackpressureSignal>> {
        self.backpressure_rx_template.take()
    }

    /// Replay unpublished events from the WAL after reconnection.
    ///
    /// This should be called after a successful [`connect()`](Self::connect)
    /// following a disconnection or restart. It reads all events from the WAL
    /// and attempts to publish those that haven't been marked as published.
    ///
    /// # Returns
    ///
    /// The number of events successfully replayed
    ///
    /// # Errors
    ///
    /// Returns `EventBusConnectorError::Wal` if WAL replay fails
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use procmond::event_bus_connector::EventBusConnector;
    /// use std::path::PathBuf;
    ///
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let mut connector = EventBusConnector::new(PathBuf::from("/tmp/wal")).await?;
    /// connector.connect().await?;
    ///
    /// // Replay any events from previous run
    /// let replayed = connector.replay_wal().await?;
    /// println!("Replayed {} events from WAL", replayed);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn replay_wal(&mut self) -> EventBusConnectorResult<usize> {
        info!("Starting WAL replay");

        // Use replay_entries to get full entries with sequences and event types
        let entries = self.wal_entries().await?;
        let total = entries.len();

        if total == 0 {
            info!("No events to replay from WAL");
            return Ok(0);
        }

        info!(event_count = total, "Replaying events from WAL");

        let mut replayed = 0_usize;
        let mut last_successful_sequence = 0_u64;

        for entry in entries {
            // Resolve the topic from the stored event type.
            // `None` means a legacy WAL entry written before event_type was
            // persisted; default to Start to preserve backward compatibility.
            // An unrecognised string is a data integrity error: skip the entry
            // rather than misrouting it (e.g. Stop → Start causes stale tracking).
            let event_type = match entry.event_type.as_deref() {
                None => ProcessEventType::Start,
                Some(s) => match ProcessEventType::from_type_string(s) {
                    Ok(t) => t,
                    Err(e) => {
                        error!(
                            sequence = entry.sequence,
                            event_type = s,
                            error = %e,
                            "Skipping WAL entry with unrecognised event type to prevent misrouting"
                        );
                        continue;
                    }
                },
            };
            let topic = event_type.topic();
            let event = entry.event;

            if self.connected {
                match self.publish_to_broker(&event, topic, entry.sequence).await {
                    Ok(()) => {
                        replayed = replayed.saturating_add(1);
                        // Track the actual WAL sequence for proper cleanup
                        last_successful_sequence = entry.sequence;
                    }
                    Err(e) => {
                        warn!(
                            sequence = entry.sequence,
                            error = %e,
                            "Failed to replay event, stopping replay"
                        );
                        self.connected = false;
                        // Buffer this event and remaining ones
                        let buffered_event =
                            BufferedEvent::new(entry.sequence, event, topic.to_owned());
                        if self.add_to_buffer(buffered_event).is_err() {
                            warn!("Buffer full during WAL replay, some events may be lost");
                        }
                        break;
                    }
                }
            } else {
                // Lost connection during replay - buffer remaining events
                let buffered_event = BufferedEvent::new(entry.sequence, event, topic.to_owned());
                if self.add_to_buffer(buffered_event).is_err() {
                    warn!("Buffer full during WAL replay, some events may be lost");
                    break;
                }
            }
        }

        // Mark replayed events as published in WAL using actual sequence numbers
        if last_successful_sequence > 0
            && let Err(e) = self.wal.mark_published(last_successful_sequence).await
        {
            warn!(
                sequence = last_successful_sequence,
                error = %e,
                "Failed to mark replayed events as published"
            );
        }

        // Also flush the in-memory buffer
        let buffer_flushed = self.flush_buffer().await;

        info!(
            wal_replayed = replayed,
            buffer_flushed = buffer_flushed,
            "WAL replay completed"
        );

        Ok(replayed.saturating_add(buffer_flushed))
    }

    /// Gracefully shutdown the connector.
    ///
    /// This attempts to flush any buffered events before closing the connection.
    /// The WAL is not affected and can be replayed on next startup.
    ///
    /// # Note
    ///
    /// Client shutdown errors are logged but not propagated, as shutdown is
    /// best-effort. The connector will be marked as disconnected regardless
    /// of whether the underlying client shutdown succeeds.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use procmond::event_bus_connector::EventBusConnector;
    /// use std::path::PathBuf;
    ///
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let mut connector = EventBusConnector::new(PathBuf::from("/tmp/wal")).await?;
    /// connector.connect().await?;
    ///
    /// // ... use connector ...
    ///
    /// connector.shutdown().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn shutdown(&mut self) -> EventBusConnectorResult<()> {
        info!("Shutting down EventBusConnector");

        // Try to flush buffer before shutdown
        if self.connected {
            let flushed = self.flush_buffer().await;
            debug!(flushed = flushed, "Flushed buffer before shutdown");
        }

        // Close the client connection. The client is held behind `Arc` so other
        // tasks can briefly clone it for async work without holding our lock.
        //
        // Strategy: always fire the non-consuming `shutdown_signal()` first so
        // background tasks exit immediately regardless of outstanding clones.
        // Then try `Arc::into_inner` to reclaim ownership for the full
        // consuming `shutdown().await` (which also awaits task JoinHandles and
        // closes the transport). If clones remain, the signal has already
        // stopped the background tasks; the struct itself is dropped when the
        // last clone drops.
        if let Some(client_arc) = self.client.take() {
            let signaled = client_arc.shutdown_signal();
            if !signaled {
                debug!(
                    "EventBusClient shutdown signal not delivered - no active receivers (background tasks already exited)"
                );
            }
            match Arc::into_inner(client_arc) {
                Some(client) => {
                    if let Err(e) = client.shutdown().await {
                        error!(error = %e, "Error during client shutdown");
                    }
                }
                None => {
                    warn!(
                        "EventBusClient has outstanding Arc references; skipped consuming shutdown, but background tasks received the shutdown signal and will exit"
                    );
                }
            }
        }

        self.connected = false;

        info!(
            buffered_events = self.buffer.len(),
            buffer_bytes = self.buffer_size_bytes,
            "EventBusConnector shutdown complete"
        );

        Ok(())
    }

    /// Check if currently connected to the broker.
    ///
    /// Note that this reflects the last known connection state. The actual
    /// connection may have been lost since the last operation.
    ///
    /// # Returns
    ///
    /// `true` if connected, `false` otherwise
    pub const fn is_connected(&self) -> bool {
        self.connected
    }

    /// Get the current buffer usage as a percentage (0-100).
    ///
    /// This can be used for monitoring and alerting on buffer pressure.
    ///
    /// # Returns
    ///
    /// Buffer usage percentage (0-100)
    #[allow(clippy::arithmetic_side_effects)] // Division by non-zero is safe
    #[allow(clippy::integer_division)] // Integer precision is acceptable for percentage
    pub fn buffer_usage_percent(&self) -> u8 {
        if self.max_buffer_size == 0 {
            return 100;
        }

        let usage = self.buffer_size_bytes.saturating_mul(100) / self.max_buffer_size;

        // Clamp to u8 range
        #[allow(clippy::as_conversions)]
        // Safe: result is 0-100 after division by max_buffer_size
        {
            usage.min(100) as u8
        }
    }

    /// Get current buffer size in bytes.
    pub const fn buffer_size_bytes(&self) -> usize {
        self.buffer_size_bytes
    }

    /// Get number of buffered events.
    pub fn buffered_event_count(&self) -> usize {
        self.buffer.len()
    }

    /// Clone the current broker client handle without holding the connector lock.
    ///
    /// Callers that hold the connector behind `Arc<RwLock<...>>` should acquire
    /// the read guard, call this to obtain an owned `Arc<EventBusClient>`, and
    /// drop the guard before issuing any async broker calls. This satisfies the
    /// workspace `clippy::await_holding_lock = "deny"` rule.
    ///
    /// Returns `None` when disconnected.
    #[must_use]
    pub fn client_arc(&self) -> Option<Arc<EventBusClient>> {
        self.client.clone()
    }

    /// Subscribe to topic patterns on the broker.
    ///
    /// Returns a receiver for bus events matching the given topic patterns.
    /// The subscription is created on the underlying `EventBusClient`.
    ///
    /// # Arguments
    ///
    /// * `subscriber_id` - Unique identifier for this subscription
    /// * `topic_patterns` - Topic patterns to subscribe to (supports wildcards)
    ///
    /// # Errors
    ///
    /// - `EventBusConnectorError::Connection` if not connected
    /// - `EventBusConnectorError::EventBus` if subscription fails
    pub async fn subscribe(
        &self,
        subscriber_id: &str,
        topic_patterns: Vec<String>,
    ) -> EventBusConnectorResult<tokio::sync::mpsc::Receiver<daemoneye_eventbus::BusEvent>> {
        let client = self.client.as_ref().ok_or_else(|| {
            EventBusConnectorError::Connection("Not connected to broker".to_owned())
        })?;

        let subscription = daemoneye_eventbus::EventSubscription {
            subscriber_id: subscriber_id.to_owned(),
            capabilities: daemoneye_eventbus::SourceCaps {
                event_types: vec!["control".to_owned()],
                collectors: vec![],
                max_priority: 0,
            },
            event_filter: None,
            correlation_filter: None,
            topic_patterns: Some(topic_patterns),
            enable_wildcards: true,
            include_control: false,
        };

        client
            .subscribe(subscription)
            .await
            .map_err(|e| EventBusConnectorError::EventBus(e.to_string()))
    }

    /// Subscribe to topic patterns on the broker with opt-in Control delivery.
    ///
    /// Returns a `(event_rx, control_rx)` tuple of parallel receivers.
    /// `control_rx` carries raw [`daemoneye_eventbus::Message`] envelopes for
    /// `MessageType::Control` messages on matching topics — used by procmond
    /// to receive lifecycle signals (`BeginMonitoring`) and per-collector RPC
    /// requests from the agent.
    ///
    /// See [`EventSubscription::include_control`](daemoneye_eventbus::EventSubscription::include_control)
    /// for the wire-level semantics.
    ///
    /// # Arguments
    ///
    /// * `subscriber_id` - Unique identifier for this subscription
    /// * `topic_patterns` - Topic patterns to subscribe to (supports wildcards)
    ///
    /// # Errors
    ///
    /// - `EventBusConnectorError::Connection` if not connected
    /// - `EventBusConnectorError::EventBus` if subscription fails
    pub async fn subscribe_with_control(
        &self,
        subscriber_id: &str,
        topic_patterns: Vec<String>,
    ) -> EventBusConnectorResult<(
        tokio::sync::mpsc::Receiver<daemoneye_eventbus::BusEvent>,
        tokio::sync::mpsc::Receiver<daemoneye_eventbus::Message>,
    )> {
        let client = self.client.as_ref().ok_or_else(|| {
            EventBusConnectorError::Connection("Not connected to broker".to_owned())
        })?;

        let subscription = daemoneye_eventbus::EventSubscription {
            subscriber_id: subscriber_id.to_owned(),
            capabilities: daemoneye_eventbus::SourceCaps {
                event_types: vec!["control".to_owned()],
                collectors: vec![],
                max_priority: 0,
            },
            event_filter: None,
            correlation_filter: None,
            topic_patterns: Some(topic_patterns),
            enable_wildcards: true,
            include_control: true,
        };

        client
            .subscribe_with_control(subscription)
            .await
            .map_err(|e| EventBusConnectorError::EventBus(e.to_string()))
    }

    /// Publish raw bytes to a topic on the broker.
    ///
    /// This is used for control messages (RPC responses, heartbeats) that are
    /// not `ProcessEvent` types. Unlike [`publish`](Self::publish), this method
    /// does not write to the WAL or buffer on failure.
    ///
    /// # Arguments
    ///
    /// * `topic` - The topic to publish to
    /// * `payload` - The serialized payload bytes
    ///
    /// # Errors
    ///
    /// - `EventBusConnectorError::Connection` if not connected
    /// - `EventBusConnectorError::EventBus` if publish fails
    pub async fn publish_raw(&self, topic: &str, payload: Vec<u8>) -> EventBusConnectorResult<()> {
        let client = self.client.as_ref().ok_or_else(|| {
            EventBusConnectorError::Connection("Not connected to broker".to_owned())
        })?;

        // Publish as a control message to the topic — the broker routes it
        // through topic matching to all subscribers on that topic.
        client
            .publish_control(topic, payload)
            .await
            .map_err(|e| EventBusConnectorError::EventBus(e.to_string()))?;

        debug!(
            topic = %topic,
            "Published control message to topic"
        );

        Ok(())
    }

    // === Private Helper Methods ===

    /// Publish an event to the broker.
    async fn publish_to_broker(
        &self,
        event: &ProcessEvent,
        topic: &str,
        sequence: u64,
    ) -> EventBusConnectorResult<()> {
        let client = self.client.as_ref().ok_or_else(|| {
            EventBusConnectorError::Connection("Not connected to broker".to_owned())
        })?;

        // Convert collector_core::ProcessEvent to eventbus ProcessEvent, carrying
        // the durable WAL `sequence` so the agent can dedup on (source, source_seq).
        let eventbus_event = Self::convert_to_eventbus_event(event, sequence);
        let collection_event = EventBusCollectionEvent::Process(eventbus_event);

        // Generate correlation ID
        let correlation_id = uuid::Uuid::new_v4().to_string();

        client
            .publish(topic, collection_event, Some(correlation_id))
            .await
            .map_err(|e| EventBusConnectorError::EventBus(e.to_string()))?;

        debug!(topic = %topic, pid = event.pid, "Event published to broker");

        Ok(())
    }

    /// Convert collector_core ProcessEvent to eventbus ProcessEvent, stamping the
    /// producer's durable WAL `sequence` into metadata as the agent's idempotency
    /// `source_seq` (T3 · U6).
    fn convert_to_eventbus_event(event: &ProcessEvent, sequence: u64) -> EventBusProcessEvent {
        use std::collections::HashMap;

        let mut metadata = HashMap::new();
        metadata.insert(
            daemoneye_eventbus::SOURCE_SEQ_METADATA_KEY.to_owned(),
            sequence.to_string(),
        );

        EventBusProcessEvent {
            pid: event.pid,
            name: event.name.clone(),
            command_line: event.command_line.join(" ").into(),
            executable_path: event.executable_path.clone(),
            ppid: event.ppid,
            start_time: event.start_time,
            metadata,
        }
    }

    /// Buffer an event when disconnected.
    fn buffer_event(
        &mut self,
        sequence: u64,
        event: ProcessEvent,
        topic: String,
    ) -> EventBusConnectorResult<()> {
        let buffered = BufferedEvent::new(sequence, event, topic);
        self.add_to_buffer(buffered)
    }

    /// Add a buffered event to the queue with overflow protection.
    fn add_to_buffer(&mut self, event: BufferedEvent) -> EventBusConnectorResult<()> {
        // Check if adding would exceed max buffer size
        let new_size = self.buffer_size_bytes.saturating_add(event.size_bytes);
        if new_size > self.max_buffer_size {
            error!(
                current_size = self.buffer_size_bytes,
                event_size = event.size_bytes,
                max_size = self.max_buffer_size,
                "Buffer overflow - rejecting event"
            );
            return Err(EventBusConnectorError::BufferOverflow);
        }

        // Track previous usage for backpressure detection
        let previous_usage = self.buffer_usage_percent();

        // Add to buffer
        self.buffer_size_bytes = new_size;
        self.buffer.push_back(event);

        // Check for backpressure threshold crossing
        let current_usage = self.buffer_usage_percent();
        self.check_backpressure(previous_usage, current_usage);

        debug!(
            buffered_events = self.buffer.len(),
            buffer_bytes = self.buffer_size_bytes,
            usage_percent = current_usage,
            "Event buffered"
        );

        Ok(())
    }

    /// Flush the in-memory buffer to the broker.
    async fn flush_buffer(&mut self) -> usize {
        if !self.connected || self.buffer.is_empty() {
            return 0;
        }

        let mut flushed = 0_usize;
        let previous_usage = self.buffer_usage_percent();

        while let Some(buffered) = self.buffer.pop_front() {
            match self
                .publish_to_broker(&buffered.event, &buffered.topic, buffered.sequence)
                .await
            {
                Ok(()) => {
                    self.buffer_size_bytes =
                        self.buffer_size_bytes.saturating_sub(buffered.size_bytes);
                    flushed = flushed.saturating_add(1);

                    // Mark as published in WAL
                    if let Err(e) = self.wal.mark_published(buffered.sequence).await {
                        warn!(
                            sequence = buffered.sequence,
                            error = %e,
                            "Failed to mark buffered event as published"
                        );
                    }
                }
                Err(e) => {
                    // Put event back and stop flushing
                    warn!(error = %e, "Failed to flush buffered event");
                    self.buffer.push_front(buffered);
                    self.connected = false;
                    break;
                }
            }
        }

        // Check for backpressure release
        let current_usage = self.buffer_usage_percent();
        self.check_backpressure(previous_usage, current_usage);

        flushed
    }

    /// Check and emit backpressure signals based on buffer usage.
    ///
    /// Signals are best-effort - if the receiver is dropped or the channel is full,
    /// the failure is logged at debug level and processing continues.
    fn check_backpressure(&self, previous_usage: u8, current_usage: u8) {
        const HIGH_WATER_MARK: u8 = 70;
        const LOW_WATER_MARK: u8 = 50;

        // Check for activation (crossing above high water mark)
        if previous_usage < HIGH_WATER_MARK && current_usage >= HIGH_WATER_MARK {
            if let Err(e) = self.backpressure_tx.try_send(BackpressureSignal::Activated) {
                debug!(
                    error = %e,
                    usage = current_usage,
                    "Failed to send backpressure activation signal (receiver may be dropped)"
                );
            }
            info!(usage = current_usage, "Backpressure activated");
        }

        // Check for release (crossing below low water mark)
        if previous_usage >= LOW_WATER_MARK && current_usage < LOW_WATER_MARK {
            if let Err(e) = self.backpressure_tx.try_send(BackpressureSignal::Released) {
                debug!(
                    error = %e,
                    usage = current_usage,
                    "Failed to send backpressure release signal (receiver may be dropped)"
                );
            }
            info!(usage = current_usage, "Backpressure released");
        }
    }
}
