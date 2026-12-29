//! `DaemonEye` Agent Library
//!
//! This library provides the core functionality for the `DaemonEye` detection orchestrator,
//! including embedded `EventBus` broker management, IPC client functionality, and IPC server
//! management for CLI communication.

#![forbid(unsafe_code)]

pub mod alert_publisher;
pub mod alert_sinks;
pub mod broker_manager;
pub mod collector_admission;
pub mod collector_config;
pub mod collector_registry;
pub mod detection_cycle;
pub mod health;
pub mod ipc_server;
pub mod pushdown_renewal;
pub mod recovery;

#[cfg(unix)]
pub use broker_manager::LifecycleUnavailable;
pub use broker_manager::{AgentState, BrokerHealth, BrokerManager};
pub use collector_admission::{AdmissionError, CollectorAdmission};
pub use collector_config::{CollectorConfigError, CollectorEntry, CollectorsConfig};
pub use collector_registry::{CollectorRegistry, HeartbeatStatus, RegistryError};
pub use health::{HealthState, wait_for_healthy};
pub use ipc_server::{IpcServerHealth, IpcServerManager, create_cli_ipc_config};
pub use pushdown_renewal::{RenewalOutcome, TaskDispatch, run_renewal_cycle};
pub use recovery::{RecoveryAction, RecoveryError, RecoveryResult, execute_recovery};
