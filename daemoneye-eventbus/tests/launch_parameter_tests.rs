//! No request can set what a launched collector executes, its arguments, environment or directory.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use daemoneye_eventbus::process_manager::{
    CollectorConfig, CollectorProcessManager, ProcessManagerConfig,
};
use daemoneye_eventbus::rpc::{
    CollectorLifecycleRequest, CollectorOperation, CollectorRpcService, RpcRequest, RpcStatus,
    ServiceCapabilities, TimeoutLimits,
};
use daemoneye_eventbus::{ConfigManager, ConfigManagerError};

/// What the launched process saw.
struct Observed {
    working_dir: String,
    env_probe: String,
    args: String,
}

/// Send `request` as a Start and report what the launched process saw.
async fn launch(dir: &Path, request: CollectorLifecycleRequest) -> Observed {
    let script = dir.join("probe.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\nout=\"$(dirname \"$0\")/observed\"\n\
         { pwd -P; echo \"${LAUNCH_PROBE-unset}\"; echo \"args:$*\"; } > \"$out.tmp\"\n\
         mv \"$out.tmp\" \"$out\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let manager = CollectorProcessManager::new(ProcessManagerConfig {
        collector_binaries: HashMap::from([("probe".to_owned(), script)]),
        ..ProcessManagerConfig::default()
    });
    let service = CollectorRpcService::new(
        "svc".to_owned(),
        ServiceCapabilities {
            operations: vec![CollectorOperation::Start],
            max_concurrent_requests: 1,
            timeout_limits: TimeoutLimits {
                min_timeout_ms: 1000,
                max_timeout_ms: 60_000,
                default_timeout_ms: 30_000,
            },
            supported_collectors: vec![],
        },
        Arc::clone(&manager),
    );

    let response = service
        .handle_request(RpcRequest::lifecycle(
            "client".to_owned(),
            "control.collector.probe".to_owned(),
            CollectorOperation::Start,
            request,
            Duration::from_secs(30),
        ))
        .await;
    assert_eq!(
        response.status,
        RpcStatus::Success,
        "{:?}",
        response.error_details
    );

    let observed = dir.join("observed");
    tokio::time::timeout(Duration::from_secs(60), async {
        while !observed.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the launched process reports what it saw");
    let report = std::fs::read_to_string(observed).unwrap();

    let mut lines = report.lines().map(str::to_owned);
    Observed {
        working_dir: lines.next().unwrap(),
        env_probe: lines.next().unwrap(),
        args: lines.next().unwrap(),
    }
}

#[tokio::test]
async fn a_start_request_cannot_set_an_environment_variable() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = CollectorLifecycleRequest::start("probe", None);
    request.environment = Some(HashMap::from([(
        "LAUNCH_PROBE".to_owned(),
        "injected".to_owned(),
    )]));

    assert_eq!(launch(dir.path(), request).await.env_probe, "unset");
}

#[tokio::test]
async fn a_start_request_cannot_set_the_working_directory() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let mut request = CollectorLifecycleRequest::start("probe", None);
    request.working_directory = Some(elsewhere.path().to_string_lossy().into_owned());

    let inherited = std::env::current_dir().unwrap().canonicalize().unwrap();
    assert_eq!(
        launch(dir.path(), request).await.working_dir,
        inherited.to_string_lossy()
    );
}

#[tokio::test]
async fn a_start_request_cannot_add_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let request = CollectorLifecycleRequest::start(
        "probe",
        Some(HashMap::from([(
            "audit-ledger".to_owned(),
            serde_json::json!("/tmp/injected"),
        )])),
    );

    assert_eq!(launch(dir.path(), request).await.args, "args:");
}

#[tokio::test]
async fn a_config_update_naming_a_launch_parameter_is_rejected_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let initial = CollectorConfig {
        binary_path: "/bin/sh".into(),
        ..CollectorConfig::default()
    };
    let path = dir.path().join("probe.toml");
    let on_disk = toml::to_string_pretty(&initial).unwrap();
    std::fs::write(&path, &on_disk).unwrap();
    let manager = ConfigManager::new(dir.path().to_path_buf());

    for (key, value) in [
        ("binary_path", serde_json::json!("/bin/ls")),
        ("args", serde_json::json!(["--injected"])),
        ("env", serde_json::json!({"LD_PRELOAD": "/tmp/x.so"})),
        ("working_dir", serde_json::json!("/tmp")),
    ] {
        for validate_only in [false, true] {
            // A legal change travels with the launch key, so "changes nothing" covers both.
            let changes = HashMap::from([
                ("max_restarts".to_owned(), serde_json::json!(9)),
                (key.to_owned(), value.clone()),
            ]);

            let error = manager
                .update_config("probe", changes, validate_only, true)
                .await
                .expect_err(key);

            assert!(
                matches!(&error, ConfigManagerError::LaunchParameterRejected(name) if name == key),
                "{key}: {error}"
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), on_disk, "{key}");
            let cached = manager.get_config("probe").await.unwrap();
            assert_eq!(cached.binary_path, initial.binary_path, "{key}");
            assert_eq!(cached.max_restarts, initial.max_restarts, "{key}");
            assert!(cached.args.is_empty() && cached.env.is_empty(), "{key}");
            assert_eq!(cached.working_dir, None, "{key}");
        }
    }
}

#[tokio::test]
async fn a_collector_id_that_leaves_the_config_directory_writes_nothing() {
    let root = tempfile::tempdir().unwrap();
    let config_dir = root.path().join("configs");
    std::fs::create_dir_all(&config_dir).unwrap();
    // A loadable config outside the directory, so only the id check can refuse.
    let outside = root.path().join("escape.toml");
    let on_disk = toml::to_string_pretty(&CollectorConfig {
        binary_path: "/bin/sh".into(),
        ..CollectorConfig::default()
    })
    .unwrap();
    std::fs::write(&outside, &on_disk).unwrap();
    let manager = ConfigManager::new(config_dir);
    let changes = HashMap::from([("max_restarts".to_owned(), serde_json::json!(9))]);

    let error = manager
        .update_config("../escape", changes, false, false)
        .await
        .expect_err("an id with a path in it");

    assert!(error.to_string().contains("plain file name"), "{error}");
    assert!(manager.delete_config("../escape").await.is_err());
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), on_disk);
}
