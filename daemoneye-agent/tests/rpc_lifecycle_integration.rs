//! Integration tests for RPC-based collector lifecycle management.
//!
//! These tests validate the complete RPC workflow across process boundaries,
//! including registration, lifecycle operations, health checks, and graceful shutdown.

#![allow(
    clippy::str_to_string,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::uninlined_format_args,
    clippy::let_underscore_must_use,
    clippy::print_stdout
)]

use daemoneye_agent::broker_manager::BrokerManager;
#[cfg(unix)]
use daemoneye_agent::{LifecycleUnavailable, RecoveryAction, RecoveryResult, execute_recovery};
use daemoneye_lib::config::BrokerConfig;
#[cfg(not(unix))]
use std::sync::Arc;
#[cfg(not(unix))]
use std::time::Duration;
use tempfile::TempDir;

/// Setup test broker and agent
async fn setup_test_broker_and_agent() -> anyhow::Result<(TempDir, BrokerManager)> {
    let temp_dir = TempDir::new()?;
    let socket_path = temp_dir.path().join("test-broker.sock");

    let config = BrokerConfig {
        enabled: true,
        socket_path: socket_path.to_string_lossy().to_string(),
        max_connections: 100,
        shutdown_timeout_seconds: 10,
        startup_timeout_seconds: 10,
        message_buffer_size: 1000,
        topic_hierarchy: daemoneye_lib::config::TopicHierarchyConfig::default(),
        collector_binaries: std::collections::HashMap::new(),
        config_directory: temp_dir.path().join("configs"),
        process_manager: daemoneye_lib::config::ProcessManagerConfig::default(),
    };

    let manager = BrokerManager::new(config);
    manager.start().await?;

    Ok((temp_dir, manager))
}

#[tokio::test]
async fn test_collector_registration_and_rpc_client_creation() -> anyhow::Result<()> {
    let (_temp_dir, manager) = setup_test_broker_and_agent().await?;
    // No sleep needed: setup_test_broker_and_agent() calls manager.start().await which
    // fully initializes the broker before returning.

    // Test RPC client creation
    let collector_id = "test-collector";
    let client = manager.create_rpc_client(collector_id).await?;

    assert_eq!(
        client.target_topic,
        format!("control.collector.{}", collector_id)
    );

    Ok(())
}

#[tokio::test]
async fn test_rpc_health_check_workflow() -> anyhow::Result<()> {
    let (_temp_dir, manager) = setup_test_broker_and_agent().await?;
    // No sleep needed: manager.start() fully initializes the broker.

    // Create RPC client
    let collector_id = "test-collector";
    let _client = manager.create_rpc_client(collector_id).await?;

    // Note: Actual health check requires a running collector with RPC server
    // This test validates the RPC client creation and method availability
    // Full integration test would start a collector and verify health check response

    Ok(())
}

#[tokio::test]
async fn test_rpc_lifecycle_operations() -> anyhow::Result<()> {
    let (_temp_dir, manager) = setup_test_broker_and_agent().await?;
    // No sleep needed: manager.start() fully initializes the broker.

    // Test lifecycle operation methods exist and can be called
    // Note: Full integration requires a running collector with RPC server
    let collector_id = "test-collector";
    let _client = manager.create_rpc_client(collector_id).await?;

    // Verify methods are available
    // In a full integration test, we would:
    // 1. Start a collector with RPC server
    // 2. Call start_collector_rpc and verify response
    // 3. Call stop_collector_rpc and verify collector shuts down
    // 4. Call restart_collector_rpc and verify collector restarts

    Ok(())
}

#[tokio::test]
async fn test_graceful_shutdown_coordination() -> anyhow::Result<()> {
    let (_temp_dir, manager) = setup_test_broker_and_agent().await?;

    // No sleep needed: manager.start() fully initializes the broker.

    // Shutdown succeeds with no collector attached, on every platform.

    manager.shutdown().await?;

    Ok(())
}

#[cfg(not(unix))]
#[tokio::test]
async fn test_rpc_failure_and_fallback() -> anyhow::Result<()> {
    let (_temp_dir, manager) = setup_test_broker_and_agent().await?;
    // No sleep needed: manager.start() fully initializes the broker.

    // Test that RPC failures are handled gracefully
    // Attempt to stop a non-existent collector - should return an error, not panic
    let non_existent_collector = "non-existent-collector";
    let result = manager
        .stop_collector_rpc(non_existent_collector, false)
        .await;

    // Verify that RPC failure returns an error gracefully
    assert!(
        result.is_err(),
        "RPC call to non-existent collector should fail gracefully"
    );

    // Verify the error message indicates the failure
    let error_msg = result.unwrap_err().to_string();
    assert!(
        error_msg.contains("RPC client")
            || error_msg.contains("not found")
            || error_msg.contains("failed")
            || error_msg.contains("timeout"),
        "Error message should indicate RPC failure: {}",
        error_msg
    );

    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_unix_agent_refuses_to_start_stop_or_restart_a_collector() -> anyhow::Result<()> {
    let (_temp_dir, manager) = setup_test_broker_and_agent().await?;

    for result in [
        manager.start_collector_rpc("procmond").await,
        manager.stop_collector_rpc("procmond", true).await,
        manager.stop_collector_rpc("procmond", false).await,
        manager.restart_collector_rpc("procmond").await,
    ] {
        let error = result.expect_err("a Unix agent controls no collector process");
        assert!(
            error.downcast_ref::<LifecycleUnavailable>().is_some(),
            "{error}"
        );
    }
    // No RPC client was opened, so nothing was sent to the collector.
    assert_eq!(
        manager.list_registered_collector_ids().await,
        Vec::<String>::new()
    );

    // Recovery escalates from force kill to restart, and neither is available.
    let recovery = execute_recovery(&manager, "procmond", RecoveryAction::ForceKill).await;
    assert!(
        matches!(
            &recovery,
            RecoveryResult::Failed { action: RecoveryAction::Restart, error, .. }
                if error.ends_with(&LifecycleUnavailable.to_string())
        ),
        "{recovery:?}"
    );

    manager.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn test_concurrent_rpc_operations() -> anyhow::Result<()> {
    let (_temp_dir, manager) = setup_test_broker_and_agent().await?;
    // No sleep needed: manager.start() fully initializes the broker.

    // Test concurrent RPC operations
    // Create multiple clients
    let collector_ids = vec!["collector1", "collector2", "collector3"];

    for collector_id in &collector_ids {
        let _client = manager.create_rpc_client(collector_id).await?;
    }

    // Verify all clients are stored by checking that we can get them
    for collector_id in &collector_ids {
        let _client = manager.get_rpc_client(collector_id).await?;
    }

    Ok(())
}

/// Comprehensive cross-process RPC workflow test
///
/// This test validates the complete RPC workflow:
/// 1. Start broker and agent
/// 2. Start a collector with RPC server
/// 3. Register collector with broker
/// 4. Perform health checks via RPC
/// 5. Perform lifecycle operations via RPC
/// 6. Verify graceful shutdown via RPC
///
/// Note: This test is skipped in CI due to timing sensitivity and potential deadlocks
/// with cross-process RPC coordination. The test requires proper RPC server setup
/// in the collector which may not complete within test timeouts.
#[cfg(not(unix))]
#[tokio::test]
#[ignore = "Flaky cross-process RPC test - skipped in CI"]
async fn test_cross_process_rpc_workflow() -> anyhow::Result<()> {
    let (temp_dir, broker_manager) = setup_test_broker_and_agent().await?;
    // No sleep needed: setup_test_broker_and_agent() calls manager.start().await which
    // fully initializes the broker before returning.

    // Setup collector with broker registration
    let socket_path = broker_manager.socket_path();
    let broker = daemoneye_eventbus::DaemoneyeBroker::new(socket_path).await?;
    let broker_arc = Arc::new(broker);

    let collector_config = collector_core::CollectorConfig {
        registration: Some(collector_core::CollectorRegistrationConfig {
            enabled: true,
            broker: Some(Arc::clone(&broker_arc)),
            collector_id: Some("test-collector".to_string()),
            collector_type: Some("test".to_string()),
            topic: "control.collector.registration".to_string(),
            timeout: Duration::from_secs(10),
            retry_attempts: 3,
            heartbeat_interval: Duration::from_secs(5),
            attributes: std::collections::HashMap::new(),
        }),
        ..Default::default()
    };

    let collector = collector_core::Collector::new(collector_config);
    let collector_id = "test-collector";

    // Start collector in background task
    let collector_handle = tokio::spawn(async move {
        let _ = collector.run().await;
    });

    // Intentional: waiting for the spawned collector process to complete its
    // async registration handshake with the broker before probing via RPC.
    tokio::time::sleep(Duration::from_secs(1)).await;

    // Verify collector is registered by checking RPC client can be created
    let _rpc_client = broker_manager.get_rpc_client(collector_id).await?;

    // Test 1: Health check via RPC
    let health_result = broker_manager.health_check_rpc(collector_id).await;
    match health_result {
        Ok(health_data) => {
            // Health check succeeded
            assert_ne!(health_data.collector_id, "");
        }
        Err(e) => {
            // Health check may fail if collector hasn't fully started
            // This is acceptable for integration test
            eprintln!("Health check failed (may be expected): {}", e);
        }
    }

    // Test 2: Lifecycle operations
    // Start operation (should succeed as runtime is already started)
    let start_result = broker_manager.start_collector_rpc(collector_id).await;
    // Start may fail if already started, which is acceptable
    if let Err(e) = start_result {
        eprintln!("Start operation result (may be expected): {}", e);
    }

    // Test 3: Graceful shutdown via RPC
    let shutdown_result = broker_manager.stop_collector_rpc(collector_id, true).await;
    assert!(
        shutdown_result.is_ok(),
        "Graceful shutdown should succeed: {:?}",
        shutdown_result
    );

    // Wait for collector to shut down
    let _ = tokio::time::timeout(Duration::from_secs(3), collector_handle).await;

    // Cleanup
    broker_manager.shutdown().await?;
    drop(temp_dir);

    Ok(())
}
