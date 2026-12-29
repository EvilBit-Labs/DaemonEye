//! The agent's start, stop and restart paths for collectors.
//!
//! A Unix agent launches and stops no process, so each path there refuses without sending
//! anything.

use super::BrokerManager;
#[cfg(unix)]
use super::LifecycleUnavailable;
use anyhow::Result;
#[cfg(not(unix))]
use daemoneye_eventbus::rpc::{
    CollectorLifecycleRequest, CollectorOperation, RpcRequest, RpcStatus, ShutdownRequest,
    ShutdownType,
};
#[cfg(unix)]
use std::future::{Ready, ready};
#[cfg(not(unix))]
use std::time::Duration;
#[cfg(not(unix))]
use tracing::info;

// The signatures match the launching platforms, and the binary calls none of these on Unix.
#[cfg(unix)]
#[allow(dead_code, clippy::unused_self)]
impl BrokerManager {
    /// Start a collector: not available, a Unix agent launches nothing.
    pub fn start_collector_rpc(&self, _collector_id: &str) -> Ready<Result<()>> {
        ready(Err(LifecycleUnavailable.into()))
    }

    /// Stop a collector: not available on Unix.
    pub fn stop_collector_rpc(&self, _collector_id: &str, _graceful: bool) -> Ready<Result<()>> {
        ready(Err(LifecycleUnavailable.into()))
    }

    /// Restart a collector: not available on Unix.
    pub fn restart_collector_rpc(&self, _collector_id: &str) -> Ready<Result<()>> {
        ready(Err(LifecycleUnavailable.into()))
    }
}

#[cfg(not(unix))]
impl BrokerManager {
    /// Start a collector via RPC
    #[allow(dead_code)]
    pub async fn start_collector_rpc(&self, collector_id: &str) -> Result<()> {
        let client = self.get_rpc_client(collector_id).await?;
        let lifecycle_request = CollectorLifecycleRequest::start(collector_id, None);
        let request = RpcRequest::lifecycle(
            client.client_id.clone(),
            client.target_topic.clone(),
            CollectorOperation::Start,
            lifecycle_request,
            Duration::from_secs(30),
        );

        let response = client.call(request, Duration::from_secs(30)).await?;
        if response.status != RpcStatus::Success {
            anyhow::bail!("Start RPC failed: {:?}", response.error_details);
        }

        info!(collector_id = %collector_id, "Collector started via RPC");
        Ok(())
    }

    /// Stop a collector via RPC
    pub async fn stop_collector_rpc(&self, collector_id: &str, graceful: bool) -> Result<()> {
        let client = self.get_rpc_client(collector_id).await?;

        if graceful {
            let shutdown_request = ShutdownRequest {
                collector_id: collector_id.to_owned(),
                shutdown_type: ShutdownType::Graceful,
                graceful_timeout_ms: 5000,
                force_after_timeout: true,
                reason: Some("Agent-initiated graceful shutdown".to_owned()),
            };
            let request = RpcRequest::shutdown(
                client.client_id.clone(),
                client.target_topic.clone(),
                shutdown_request,
                Duration::from_secs(5),
            );

            let response = client.call(request, Duration::from_secs(5)).await?;
            if response.status != RpcStatus::Success {
                anyhow::bail!("Graceful shutdown RPC failed: {:?}", response.error_details);
            }
        } else {
            let lifecycle_request = CollectorLifecycleRequest::stop(collector_id);
            let request = RpcRequest::lifecycle(
                client.client_id.clone(),
                client.target_topic.clone(),
                CollectorOperation::Stop,
                lifecycle_request,
                Duration::from_secs(5),
            );

            let response = client.call(request, Duration::from_secs(5)).await?;
            if response.status != RpcStatus::Success {
                anyhow::bail!("Stop RPC failed: {:?}", response.error_details);
            }
        }

        info!(collector_id = %collector_id, graceful = graceful, "Collector stopped via RPC");
        Ok(())
    }

    /// Restart a collector via RPC
    #[allow(dead_code)]
    pub async fn restart_collector_rpc(&self, collector_id: &str) -> Result<()> {
        let client = self.get_rpc_client(collector_id).await?;
        let lifecycle_request = CollectorLifecycleRequest::restart(collector_id, None);
        let request = RpcRequest::lifecycle(
            client.client_id.clone(),
            client.target_topic.clone(),
            CollectorOperation::Restart,
            lifecycle_request,
            Duration::from_secs(30),
        );

        let response = client.call(request, Duration::from_secs(30)).await?;
        if response.status != RpcStatus::Success {
            anyhow::bail!("Restart RPC failed: {:?}", response.error_details);
        }

        info!(collector_id = %collector_id, "Collector restarted via RPC");
        Ok(())
    }
}
