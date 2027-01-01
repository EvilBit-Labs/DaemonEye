#![forbid(unsafe_code)]

use anyhow::Context as _;
use clap::Parser;
use collector_core::{CollectionEvent, Collector, CollectorConfig, CollectorRegistrationConfig};
use daemoneye_lib::{
    config,
    integrity::{HashComputer, HasherConfig, MultiAlgorithmHasher},
    telemetry,
};
use procmond::{
    ProcessEventSource, ProcessSourceConfig,
    audit_writer::AuditWriter,
    collector_audit::CollectorAudit,
    event_bus_connector::EventBusConnector,
    monitor_collector::{ProcmondMonitorCollector, ProcmondMonitorConfig},
    pushdown_eval::DEFAULT_COLLECTOR_ID,
    registration::{RegistrationConfig, RegistrationManager, RegistrationState},
    rpc_service::{RpcServiceConfig, RpcServiceHandler},
    security::detect_privileges,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{RwLock, mpsc};
use tracing::{debug, error, info, warn};

/// Maximum time procmond waits for `BeginMonitoring` after subscribing
/// to control topics before falling back to standalone collection.
/// Chosen empirically: 60s is long enough for a slow agent boot on
/// contested hardware, short enough that operators notice when the
/// agent is genuinely unreachable (END-297 review REL-001 / ADV-004).
const BEGIN_MONITORING_WAIT_TIMEOUT: Duration = Duration::from_mins(1);

/// Typed reason for each call to [`begin_monitoring_or_exit`]. Used purely as
/// a log label so error output is consistent and misspelling-proof across the
/// five call sites; the helper itself no longer branches on the variant — all
/// paths are treated as fatal on any actor error (see the function docstring).
#[derive(Debug, Clone, Copy)]
enum BeginMonitoringReason {
    /// Operator-opted standalone mode (CLI flag or `PROCMOND_STANDALONE=1`).
    StandaloneMode,
    /// Agent's `BeginMonitoring` broadcast arrived on
    /// `control.collector.lifecycle`.
    LifecycleSignal,
    /// Subscribe-with-control failed; falling back to immediate collection.
    BrokerUnreachable,
    /// Control channel closed before a lifecycle message arrived; falling
    /// back to standalone collection.
    ChannelClosed,
    /// Wait deadline elapsed before `BeginMonitoring` arrived; falling back
    /// to standalone collection.
    WaitTimeout,
}

impl BeginMonitoringReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::StandaloneMode => "standalone-mode",
            Self::LifecycleSignal => "lifecycle-signal",
            Self::BrokerUnreachable => "broker-unreachable",
            Self::ChannelClosed => "channel-closed",
            Self::WaitTimeout => "wait-timeout",
        }
    }
}

impl std::fmt::Display for BeginMonitoringReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Send `BeginMonitoring` to the actor, exiting the process on *any* error.
///
/// `begin_monitoring()` performs a one-time state transition from
/// `WaitingForAgent` -> `Running`. It is called exactly once per procmond
/// lifetime from each of the five call sites below, and none of those sites
/// has a retry loop — once this function returns without exiting, the actor
/// has either transitioned or it never will.
///
/// That makes the error-handling policy uniformly fatal: if the actor cannot
/// receive this signal for any reason (`ChannelFull`, `ChannelClosed`,
/// `ResponseDropped`, or a future `#[non_exhaustive]` variant), procmond
/// would hang in `WaitingForAgent` forever while the binary stays alive and
/// the supervisor (systemd, kubelet, etc.) reports it as healthy — the exact
/// zombie failure mode `ShadowHunt` is designed to catch on monitored hosts.
/// Exiting non-zero hands the problem to the supervisor, which restarts us.
///
/// The typed `reason` parameter is retained purely for log labeling so the
/// five call sites produce consistent, misspelling-proof log output.
#[allow(
    clippy::exit,
    reason = "Three of the five call sites execute inside a tokio::spawn task \
     (the lifecycle_wait_task), where returning Err propagates nowhere and \
     has no effect on process exit status. Using std::process::exit gives a \
     uniform failure shape across both main-task and spawned-task call \
     sites; supervisors observe a non-zero exit and restart procmond. \
     std::process::exit skips destructor runs, but WAL writes are committed \
     before events leave the actor (see event_bus_connector.rs) so buffered \
     events are recoverable on next startup via replay_wal()."
)]
fn begin_monitoring_or_exit(handle: &procmond::ActorHandle, reason: BeginMonitoringReason) {
    let err = match handle.begin_monitoring() {
        Ok(()) => return,
        Err(e) => e,
    };

    error!(
        error = %err,
        reason = %reason,
        "Fatal actor error after {reason} - begin_monitoring() is a one-shot \
         transition with no retry, so any failure (including ChannelFull) leaves \
         procmond hung in WaitingForAgent. Exiting so the supervisor can restart."
    );
    std::process::exit(1);
}

/// Parse and validate the collection interval argument.
///
/// Ensures the interval is within acceptable bounds (5-3600 seconds).
/// Returns a clear error message if validation fails.
fn parse_interval(s: &str) -> Result<u64, String> {
    let interval: u64 = s
        .parse()
        .map_err(|_parse_err| format!("Invalid interval '{s}': must be a number"))?;

    if interval < 5 {
        Err(format!(
            "Interval too small: {interval} seconds. Minimum allowed is 5 seconds"
        ))
    } else if interval > 3600 {
        Err(format!(
            "Interval too large: {interval} seconds. Maximum allowed is 3600 seconds (1 hour)"
        ))
    } else {
        Ok(interval)
    }
}

#[derive(Parser)]
#[command(name = "procmond")]
#[command(about = "DaemonEye Process Monitoring Daemon")]
#[command(version)]
struct Cli {
    /// Directory for the event write-ahead log, used when a broker socket is configured
    #[arg(long, default_value = daemoneye_lib::collectors_path!("wal"))]
    wal_dir: PathBuf,

    /// Log level
    #[arg(short, long, default_value = "info")]
    log_level: String,

    /// Collection interval in seconds (minimum: 5, maximum: 3600)
    #[arg(short, long, default_value = "30", value_parser = parse_interval)]
    interval: u64,

    /// Maximum processes to collect per cycle (0 = unlimited)
    #[arg(long, default_value = "0")]
    max_processes: usize,

    /// Enable enhanced metadata collection
    #[arg(long)]
    enhanced_metadata: bool,

    /// Enable executable hashing
    #[arg(long)]
    compute_hashes: bool,

    /// Start monitoring immediately without waiting for an agent `BeginMonitoring` signal (also: `PROCMOND_STANDALONE=1`)
    #[arg(long)]
    standalone: bool,
}

#[tokio::main]
pub async fn main() -> anyhow::Result<()> {
    // Parse CLI arguments first - this will handle --help and --version automatically
    let cli = Cli::parse();

    // Initialize logging
    tracing_subscriber::fmt::init();

    // Load configuration
    let config_loader = config::ConfigLoader::new("procmond");
    let config = config_loader.load()?;

    // Detect security privileges early (infallible - returns degraded on failure)
    let security_ctx = detect_privileges();
    if security_ctx.degraded_mode {
        warn!(
            platform = %security_ctx.platform,
            "Running in degraded mode - some process metadata may be unavailable"
        );
    } else {
        info!(
            platform = %security_ctx.platform,
            capabilities = ?security_ctx.capabilities,
            full_access = security_ctx.has_full_process_access,
            "Security context detected"
        );
    }

    // Initialize telemetry
    let mut telemetry = telemetry::TelemetryCollector::new("procmond".to_owned());

    // Record operation in telemetry
    let timer = telemetry::PerformanceTimer::start("process_collection".to_owned());
    let duration = timer.finish();
    telemetry.record_operation(duration);

    // Perform health check
    let health_check = telemetry.health_check();
    info!(status = %health_check.status, "Health check completed");

    // ========================================================================
    // Composition root for the shared executable-hash engine.
    //
    // When `--compute-hashes` is enabled, construct exactly one
    // `Arc<MultiAlgorithmHasher>` here and clone it into every holder
    // (actor-mode `ProcmondMonitorCollector` and standalone-mode
    // `ProcessEventSource`). Sharing the `Arc` guarantees a single
    // policy (one concurrency cap, one algorithm list, one size
    // budget) no matter which path the process runs through. The
    // hasher is `Send + Sync` and holds no per-request mutable state
    // (see `daemoneye-lib::integrity::MultiAlgorithmHasher` rustdoc),
    // so a single `Arc` is safe to share across worker tasks.
    //
    // If engine construction fails when `--compute-hashes` is set, the
    // error propagates immediately via `?` — there is no silent fallback.
    // ========================================================================
    let shared_hasher: Option<Arc<MultiAlgorithmHasher>> = if cli.compute_hashes {
        let engine = MultiAlgorithmHasher::new(HasherConfig::default())
            .context("failed to construct hash engine for --compute-hashes")?;
        let algos: Vec<_> = engine
            .supported_algorithms()
            .iter()
            .map(|a| a.wire_name())
            .collect::<Vec<_>>();
        info!(
            max_concurrent = engine.max_concurrent(),
            algorithms = ?algos,
            "procmond.hash.subsystem enabled=true"
        );
        Some(Arc::new(engine))
    } else {
        None
    };

    // Check for broker configuration via environment variable
    // DAEMONEYE_BROKER_SOCKET: If set, use actor mode with EventBusConnector
    // If not set, use standalone mode with collector-core
    let broker_socket = std::env::var("DAEMONEYE_BROKER_SOCKET").ok();

    if let Some(ref socket_path) = broker_socket {
        // ========================================================================
        // Actor Mode: Use ProcmondMonitorCollector with EventBusConnector
        // ========================================================================
        info!(
            socket_path = %socket_path,
            "Broker socket configured, starting in actor mode"
        );

        // Create actor channel (bounded, capacity: 100)
        let (actor_handle, message_receiver) = ProcmondMonitorCollector::create_channel();

        // Create ProcmondMonitorConfig from CLI arguments
        let monitor_config = ProcmondMonitorConfig {
            base_config: collector_core::MonitorCollectorConfig {
                collection_interval: Duration::from_secs(cli.interval),
                ..Default::default()
            },
            process_config: procmond::process_collector::ProcessCollectionConfig {
                collect_enhanced_metadata: cli.enhanced_metadata,
                max_processes: cli.max_processes,
                compute_executable_hashes: cli.compute_hashes,
                ..Default::default()
            },
            ..Default::default()
        };

        // Create the actor-based collector
        let mut collector = ProcmondMonitorCollector::new(monitor_config, message_receiver)?
            .with_hasher(shared_hasher.as_ref().map(Arc::clone));

        // Initialize EventBusConnector with WAL directory
        let wal_dir = cli.wal_dir.clone();

        // Ensure WAL directory exists (fail-fast to avoid confusing WAL init failures)
        std::fs::create_dir_all(&wal_dir).map_err(|e| {
            error!(
                wal_dir = ?wal_dir,
                error = %e,
                "Failed to create WAL directory"
            );
            e
        })?;

        // The WAL takes no lock of its own: this file is what stops a second procmond on the same
        // directory. Held until the process exits.
        let wal_lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(wal_dir.join("procmond.lock"))
            .with_context(|| format!("failed to open the lock file in {}", wal_dir.display()))?;
        match wal_lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                anyhow::bail!("another procmond is already using {}", wal_dir.display())
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(e).with_context(|| format!("failed to lock {}", wal_dir.display()));
            }
        }

        let mut event_bus_connector = EventBusConnector::new(wal_dir.clone())
            .await
            .with_context(|| format!("failed to open the WAL in {}", wal_dir.display()))?;

        // Attempt to connect to the broker
        match event_bus_connector.connect().await {
            Ok(()) => {
                info!("Connected to daemoneye-agent broker");

                // Replay any events from WAL (crash recovery)
                match event_bus_connector.replay_wal().await {
                    Ok(replayed) if replayed > 0 => {
                        info!(
                            replayed = replayed,
                            "Replayed events from WAL after connection"
                        );
                    }
                    Ok(_) => {
                        info!("No events to replay from WAL");
                    }
                    Err(e) => {
                        warn!(error = %e, "Failed to replay WAL, some events may be delayed");
                    }
                }
            }
            Err(e) => {
                warn!(
                    error = %e,
                    "Failed to connect to broker, will buffer events until connection available"
                );
            }
        }

        // Wrap EventBusConnector in Arc<RwLock<>> for sharing between components
        // Note: backpressure receiver is taken from collector_event_bus below, not here
        let event_bus = Arc::new(RwLock::new(event_bus_connector));

        // ========================================================================
        // Initialize Registration Manager
        // ========================================================================
        let registration_config = RegistrationConfig::default();
        let registration_manager = Arc::new(RegistrationManager::new(
            Arc::clone(&event_bus),
            actor_handle.clone(),
            registration_config,
        ));

        info!(
            collector_id = %registration_manager.collector_id(),
            "Registration manager initialized"
        );

        // Perform registration with daemoneye-agent
        info!("Registering with daemoneye-agent");
        let mut registration_failed = false;
        match registration_manager.register().await {
            Ok(response) => {
                info!(
                    collector_id = %response.collector_id,
                    heartbeat_interval_ms = response.heartbeat_interval_ms,
                    assigned_topics = ?response.assigned_topics,
                    "Registration successful"
                );
            }
            Err(e) => {
                // Log warning and force standalone mode - an unregistered collector
                // won't receive an agent BeginMonitoring broadcast, so subscribe-then-wait
                // would block forever (END-297 review COR-003).
                warn!(
                    error = %e,
                    "Registration failed, forcing standalone mode"
                );
                registration_failed = true;
            }
        }

        // Heartbeat task is spawned AFTER the control subscription is established
        // below. Tokio's `interval::tick()` fires immediately on first poll, so
        // if the heartbeat were spawned here it could publish a ready signal
        // before our `control.collector.lifecycle` subscription is registered
        // with the broker, causing an agent `BeginMonitoring` broadcast to be
        // delivered to zero subscribers (END-297 PR #178 review, copilot).

        // ========================================================================
        // Initialize RPC Service Handler
        // ========================================================================
        let rpc_config = RpcServiceConfig::default();
        let rpc_service =
            RpcServiceHandler::new(actor_handle.clone(), Arc::clone(&event_bus), rpc_config);

        info!(
            control_topic = %rpc_service.config().control_topic,
            "RPC service handler initialized"
        );

        // Create a separate EventBusConnector for the collector with its own WAL directory
        // to avoid conflicts with the shared event_bus connector.
        // Note: The collector takes ownership of its connector, while the registration
        // and RPC services share a separate connector for control messages.
        // TODO: Refactor to share the connector more elegantly when EventBusConnector
        // supports both ProcessEvent and generic message publishing.
        let collector_wal_dir = wal_dir.join("collector");
        std::fs::create_dir_all(&collector_wal_dir).map_err(|e| {
            error!(
                wal_dir = ?collector_wal_dir,
                error = %e,
                "Failed to create collector WAL directory"
            );
            e
        })?;
        let mut collector_event_bus = EventBusConnector::new(collector_wal_dir.clone())
            .await
            .with_context(|| {
                format!("failed to open the WAL in {}", collector_wal_dir.display())
            })?;

        // Open the audit ledger and record this start. A ledger that cannot be opened does not
        // stop collection; it shows as degraded health.
        let audit_config = config.audit.clone();
        let privilege_names = security_ctx.capabilities.clone();
        let mut audit = tokio::task::spawn_blocking(move || {
            let writer = AuditWriter::open(&audit_config.ledger_path, audit_config.signing_enabled);
            CollectorAudit::start(writer, privilege_names)
        })
        .await
        .context("audit ledger start-up task failed")?;
        if let Some(reason) = audit.degraded() {
            warn!(reason = %reason, "Audit ledger is not recording");
        }
        // A sequence the ledger already committed is never handed out again.
        if let Some(last) = audit.last_wal_seq() {
            collector_event_bus.raise_sequence_floor(last.saturating_add(1));
        }
        // Recover before delivery replay, then bound WAL cleanup by the ledger, so replay keeps
        // what a committing ledger has not recorded.
        match collector_event_bus.wal_entries().await {
            Ok(entries) => audit.recover(entries).await,
            Err(e) => error!(error = %e, "Audit recovery could not read the WAL"),
        }
        audit
            .wal_files_quarantined(collector_event_bus.take_quarantined_wal_files())
            .await;
        collector_event_bus
            .set_ledger_committed(audit.wal_retention_bound())
            .await;

        // Connect collector's EventBusConnector and replay WAL (required for publishing)
        match collector_event_bus.connect().await {
            Ok(()) => {
                info!("Collector EventBusConnector connected");
                if let Err(e) = collector_event_bus.replay_wal().await {
                    warn!(error = %e, "Failed to replay collector WAL");
                }
            }
            Err(e) => {
                warn!(
                    error = %e,
                    "Collector EventBusConnector failed to connect, will buffer events"
                );
            }
        }

        // Take backpressure receiver from the collector's event bus (not the shared one)
        // so the backpressure monitor listens to the correct connector
        let collector_backpressure_rx = collector_event_bus.take_backpressure_receiver();

        collector.set_audit(audit);

        collector.set_event_bus_connector(collector_event_bus);

        // Spawn backpressure monitor task if we have the receiver
        let original_interval = Duration::from_secs(cli.interval);
        let backpressure_task = collector_backpressure_rx.map_or_else(
            || {
                warn!("Backpressure receiver not available, dynamic interval adjustment disabled");
                None
            },
            |bp_rx| {
                Some(ProcmondMonitorCollector::spawn_backpressure_monitor(
                    actor_handle.clone(),
                    bp_rx,
                    original_interval,
                ))
            },
        );

        // Create event channel for the actor's output
        let (event_tx, event_rx) = mpsc::channel::<CollectionEvent>(1000);

        // Clone handles for shutdown task
        let shutdown_handle = actor_handle.clone();
        let shutdown_registration = Arc::clone(&registration_manager);

        // Spawn task to handle graceful shutdown on Ctrl+C
        let shutdown_task = tokio::spawn(async move {
            // Wait for Ctrl+C
            if let Err(e) = tokio::signal::ctrl_c().await {
                error!(error = %e, "Failed to listen for Ctrl+C signal");
                return;
            }
            info!("Received Ctrl+C, initiating graceful shutdown");

            // Deregister from agent
            if shutdown_registration.state().await == RegistrationState::Registered {
                debug!("Deregistering from daemoneye-agent");
                if let Err(e) = shutdown_registration
                    .deregister(Some("Graceful shutdown".to_owned()))
                    .await
                {
                    warn!(error = %e, "Deregistration failed");
                }
            }

            // Send graceful shutdown to actor
            match shutdown_handle.graceful_shutdown().await {
                Ok(()) => info!("Actor shutdown completed successfully"),
                Err(e) => error!(error = %e, "Actor shutdown failed"),
            }
        });

        // Subscribe-then-wait flow: subscribe to the lifecycle control topic
        // and wait for the agent's BeginMonitoring signal before transitioning
        // to Running state. Falls back to immediate-start if the `--standalone`
        // CLI flag is set, the `PROCMOND_STANDALONE=1` environment variable is
        // set, or if the subscription to the broker fails.
        //
        // Startup-ordering invariant (END-297 plan
        // `docs/plans/2026-04-18-001-feat-close-end-297-message-broker-plan.md`):
        // the lifecycle subscription must be active when the agent publishes
        // `BeginMonitoring`, otherwise the message is lost (eventbus README:
        // at-most-once delivery). The agent triggers
        // `broadcast_begin_monitoring` from `transition_to_steady_state`,
        // which fires after all expected collectors register.
        //
        // Heartbeats don't directly trigger the broadcast today — no code path
        // in `daemoneye-agent/src/broker_manager.rs` routes heartbeat arrival
        // into `broadcast_begin_monitoring`; the broadcast is only fired from
        // `transition_to_steady_state` after `wait_for_collectors_ready`
        // returns. The spawn ordering below is therefore **defensive only**:
        // the subscribe/spawn order could be reversed today without breaking
        // correctness. It's maintained as a safeguard against future agent
        // changes that might route heartbeats into the broadcast trigger.
        // The heartbeat task is spawned AFTER the subscribe block completes —
        // see the `spawn_heartbeat_task` call below.
        let standalone_mode = cli.standalone
            || std::env::var("PROCMOND_STANDALONE").ok().as_deref() == Some("1")
            || registration_failed;

        // Build the set of control topics procmond must receive on in this
        // subscription. Only `control.collector.lifecycle` is wired here —
        // it carries the agent-broadcast BeginMonitoring signal that this
        // task is waiting for.
        //
        // The per-collector RPC topic `control.collector.{id}` (HealthCheck,
        // UpdateConfig, etc.) is intentionally NOT subscribed here. Adding
        // it to this receiver would cause RPC messages to be consumed and
        // silently discarded by the lifecycle wait task (END-297 review
        // COR-002 / COR-004). RPC-over-bus delivery is a follow-up and will
        // live on its own subscription owned by `RpcServiceHandler`.
        let lifecycle_topic = "control.collector.lifecycle".to_owned();
        let control_topics = vec![lifecycle_topic.clone()];

        let mut control_rx_opt: Option<tokio::sync::mpsc::Receiver<daemoneye_eventbus::Message>> =
            None;

        if standalone_mode {
            info!(
                standalone = true,
                "Standalone escape hatch active - starting collection immediately without waiting for agent"
            );
            begin_monitoring_or_exit(&actor_handle, BeginMonitoringReason::StandaloneMode);
        } else {
            // Subscribe to control topics. If the broker is unreachable, log
            // loudly and fall back to standalone so we never silently start
            // collecting without coordination (see END-297 plan,
            // "System-Wide Impact -> Error propagation").
            //
            // Acquire the read guard only long enough to clone an owned
            // `Arc<EventBusClient>`, then drop the guard before the async
            // subscribe call — this satisfies the workspace
            // `clippy::await_holding_lock = "deny"` rule.
            let subscriber_id = format!("procmond-{}", registration_manager.collector_id());
            let client_arc = {
                let bus_guard = event_bus.read().await;
                bus_guard.client_arc()
            };
            let subscribe_result = match client_arc {
                Some(client) => {
                    let subscription = daemoneye_eventbus::EventSubscription {
                        subscriber_id: subscriber_id.clone(),
                        capabilities: daemoneye_eventbus::SourceCaps {
                            event_types: vec!["control".to_owned()],
                            collectors: vec![],
                            max_priority: 0,
                        },
                        event_filter: None,
                        correlation_filter: None,
                        topic_patterns: Some(control_topics.clone()),
                        enable_wildcards: true,
                        include_control: true,
                    };
                    client
                        .subscribe_with_control(subscription)
                        .await
                        .map_err(|e| {
                            anyhow::anyhow!("subscribe_with_control failed on {subscriber_id}: {e}")
                        })
                }
                None => Err(anyhow::anyhow!(
                    "EventBusConnector is not connected to broker; cannot subscribe to control topics for {subscriber_id}"
                )),
            };

            match subscribe_result {
                Ok((mut events_rx, control_rx)) => {
                    // debug! (not info!): subscription topology with per-collector IDs
                    // should stay out of default-level logs that may ship to less-trusted
                    // SIEM pipelines (END-297 review SEC-004).
                    debug!(
                        subscriber_id = %subscriber_id,
                        topics = ?control_topics,
                        "Subscribed to control topics; waiting for BeginMonitoring"
                    );
                    info!("Subscribed to control topics; waiting for BeginMonitoring");
                    // Drain task: subscribe_with_control returns (events_rx, control_rx)
                    // but procmond only uses the control channel. Consume and discard
                    // anything that arrives on events_rx so the channel doesn't backpressure
                    // or produce warn! spam for closed-sender (END-297 review COR-001).
                    tokio::spawn(async move {
                        while events_rx.recv().await.is_some() {
                            // Discard: procmond's subscription exists solely for control
                            // delivery; event traffic on these topics is agent-owned.
                        }
                    });
                    control_rx_opt = Some(control_rx);
                }
                Err(sub_err) => {
                    warn!(
                        error = %sub_err,
                        topics = ?control_topics,
                        "Failed to subscribe to control topics - falling back to standalone escape hatch"
                    );
                    // Loud fallback: start monitoring immediately, but record
                    // the reason so operators see it in logs.
                    begin_monitoring_or_exit(
                        &actor_handle,
                        BeginMonitoringReason::BrokerUnreachable,
                    );
                }
            }
        }

        // Now that the control subscription is registered (or we have
        // deliberately fallen back to standalone), it is safe to start the
        // heartbeat task. Starting it earlier could cause the first tick to
        // publish a ready-state heartbeat before the subscription landed with
        // the broker, losing the agent's `BeginMonitoring` broadcast.
        let heartbeat_task =
            RegistrationManager::spawn_heartbeat_task(Arc::clone(&registration_manager));
        info!("Heartbeat task started");

        // Spawn the lifecycle wait task (only if we have a control receiver).
        // It waits for any control message on `control.collector.lifecycle`
        // — any message on that topic is interpreted as BeginMonitoring for
        // now (the current agent broadcasts a single BeginMonitoring JSON
        // payload). Future message types on this topic should be filtered
        // by inspecting the payload, which is intentionally left permissive
        // here for forward compatibility.
        //
        // Defensive guard: because this subscription only requests
        // `control.collector.lifecycle`, we should never observe any other
        // topic on this receiver. If we do, it indicates a broker routing
        // bug and is logged at `warn!` rather than silently discarded.
        let wait_actor_handle = actor_handle.clone();
        let lifecycle_topic_task = lifecycle_topic.clone();
        let lifecycle_wait_task = control_rx_opt.map(|mut control_rx| {
            tokio::spawn(async move {
                // Single absolute deadline for the whole wait — a chatty control
                // stream cannot reset the window by delivering non-lifecycle
                // messages (END-297 PR #178 review, coderabbitai).
                // `checked_add` and then `unwrap_or(now)` guards against the
                // pathological far-future overflow case required by clippy's
                // `arithmetic_side_effects = deny`.
                let now = tokio::time::Instant::now();
                let deadline = now
                    .checked_add(BEGIN_MONITORING_WAIT_TIMEOUT)
                    .unwrap_or(now);
                loop {
                    match tokio::time::timeout_at(deadline, control_rx.recv()).await {
                        Ok(Some(msg)) => {
                            if msg.topic == lifecycle_topic_task {
                                info!(
                                    topic = %msg.topic,
                                    "Received lifecycle control message - transitioning to Running"
                                );
                                begin_monitoring_or_exit(
                                    &wait_actor_handle,
                                    BeginMonitoringReason::LifecycleSignal,
                                );
                                return;
                            }
                            warn!(
                                topic = %msg.topic,
                                expected_topic = %lifecycle_topic_task,
                                "Received unexpected control topic on lifecycle subscription - ignoring (broker routing bug?)"
                            );
                        }
                        Ok(None) => {
                            error!(
                                "Control channel closed before BeginMonitoring received - falling back to standalone collection"
                            );
                            begin_monitoring_or_exit(
                                &wait_actor_handle,
                                BeginMonitoringReason::ChannelClosed,
                            );
                            return;
                        }
                        Err(_elapsed) => {
                            error!(
                                timeout_secs = BEGIN_MONITORING_WAIT_TIMEOUT.as_secs(),
                                "Timed out waiting for BeginMonitoring - falling back to standalone collection"
                            );
                            begin_monitoring_or_exit(
                                &wait_actor_handle,
                                BeginMonitoringReason::WaitTimeout,
                            );
                            return;
                        }
                    }
                }
            })
        });

        // Keep RPC service reference alive for future control transport integration
        let _rpc_service = rpc_service;
        let _control_event_bus = Arc::clone(&event_bus);

        // Spawn the actor task
        let actor_task = tokio::spawn(async move {
            if let Err(e) = collector.run(event_tx).await {
                error!(error = %e, "Actor run loop failed");
            }
        });

        // Spawn task to consume events from the actor (logging only for now)
        let event_consumer_task = tokio::spawn(async move {
            let mut event_count = 0_u64;
            #[allow(clippy::shadow_same)]
            let mut event_rx = event_rx;
            while let Some(event) = event_rx.recv().await {
                event_count = event_count.saturating_add(1);
                if event_count.is_multiple_of(100) {
                    info!(total_events = event_count, "Processing collection events");
                }
                // In a full implementation, events would be sent to downstream processors
                match event {
                    CollectionEvent::Process(pe) => {
                        tracing::trace!(pid = pe.pid, name = %pe.name, "Received process event");
                    }
                    CollectionEvent::Network(_)
                    | CollectionEvent::Filesystem(_)
                    | CollectionEvent::Performance(_)
                    | CollectionEvent::TriggerRequest(_)
                    | _ => {
                        tracing::trace!("Received non-process event");
                    }
                }
            }
            info!(total_events = event_count, "Event consumer task exiting");
        });

        // Wait for actor to complete (either by shutdown or error)
        tokio::select! {
            result = actor_task => {
                if let Err(e) = result {
                    error!(error = %e, "Actor task panicked");
                }
            }
            _ = shutdown_task => {
                info!("Shutdown task completed");
            }
        }

        // Clean up backpressure monitor task
        if let Some(bp_task) = backpressure_task {
            bp_task.abort();
            info!("Backpressure monitor task aborted");
        }

        // Clean up heartbeat task
        heartbeat_task.abort();
        info!("Heartbeat task aborted");

        // Clean up lifecycle wait task (if it is still running — e.g. shutdown
        // fired before BeginMonitoring arrived).
        if let Some(wait_task) = lifecycle_wait_task {
            wait_task.abort();
            info!("Lifecycle wait task aborted");
        }

        // Wait for event consumer to exit naturally (channel sender is dropped)
        // Use a timeout to avoid hanging indefinitely
        match tokio::time::timeout(Duration::from_secs(5), event_consumer_task).await {
            Ok(Ok(())) => info!("Event consumer task completed successfully"),
            Ok(Err(e)) => error!(error = %e, "Event consumer task join error"),
            Err(_) => {
                warn!("Event consumer task did not complete within timeout");
            }
        }

        info!("Procmond actor mode shutdown complete");
    } else {
        // ========================================================================
        // Standalone Mode: Use ProcessEventSource with collector-core
        // ========================================================================
        info!("No broker socket configured, starting in standalone mode");

        // Create collector configuration
        let mut collector_config = CollectorConfig::new()
            .with_component_name("procmond".to_owned())
            .with_ipc_endpoint(daemoneye_lib::ipc::IpcConfig::default().endpoint_path)
            .with_max_event_sources(1)
            .with_event_buffer_size(1000)
            .with_shutdown_timeout(Duration::from_secs(30))
            .with_health_check_interval(Duration::from_mins(1))
            .with_telemetry(true)
            .with_debug_logging(cli.log_level == "debug");

        // Enable broker registration for RPC service (if broker becomes available)
        collector_config.registration = Some(CollectorRegistrationConfig {
            enabled: true,
            broker: None,
            collector_id: Some(DEFAULT_COLLECTOR_ID.to_owned()),
            collector_type: Some("procmond".to_owned()),
            topic: "control.collector.registration".to_owned(),
            timeout: Duration::from_secs(10),
            retry_attempts: 3,
            heartbeat_interval: Duration::from_secs(30),
            attributes: HashMap::new(),
        });

        // The one collector id, read once and used for both the event source's descriptor and the
        // registration that advertises it. Two independently-derived ids would silently plan
        // against one descriptor while validating pushed tasks against another.
        let collector_id_str = collector_config
            .registration
            .as_ref()
            .and_then(|r| r.collector_id.as_deref())
            .unwrap_or(DEFAULT_COLLECTOR_ID);

        // Create process source configuration
        let process_config = ProcessSourceConfig {
            collector_id: collector_id_str.to_owned(),
            collection_interval: Duration::from_secs(cli.interval),
            collect_enhanced_metadata: cli.enhanced_metadata,
            max_processes_per_cycle: cli.max_processes,
            compute_executable_hashes: cli.compute_hashes,
            ..Default::default()
        };

        // Create process event source with shared hasher injected.
        let process_source = ProcessEventSource::with_config(process_config)
            .with_hasher(shared_hasher.as_ref().map(Arc::clone));

        // Log RPC service status
        let registration_enabled = collector_config
            .registration
            .as_ref()
            .is_some_and(|r| r.enabled);
        if registration_enabled {
            info!(
                collector_id = %collector_id_str,
                "RPC service will be initialized after broker registration"
            );
        }

        // Create and configure collector
        let mut collector = Collector::new(collector_config);
        collector.register(Box::new(process_source))?;

        // Run the collector (handles IPC, event processing, and lifecycle management)
        collector.run().await?;
    }

    Ok(())
}
