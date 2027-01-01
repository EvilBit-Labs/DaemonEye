use insta::assert_snapshot;
use std::process::Command;
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[test]
fn shows_help() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("procmond"));
    cmd.arg("--help");

    let output = cmd.output()?;
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);

    // Demonstrate idiomatic with_settings! macro approach
    insta::with_settings!({
        filters => vec![
            // Normalize executable name: remove .exe extension on Windows
            (r"\bprocmond\.exe\b", "procmond"),
        ]
    }, {
        assert_snapshot!("procmond_help", stdout.as_ref());
    });

    Ok(())
}

#[test]
fn shows_version() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("procmond"));
    cmd.arg("--version");

    let output = cmd.output()?;
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("procmond_version", stdout);
    Ok(())
}

#[test]
fn creates_the_wal_dir_in_broker_mode() -> Result<(), Box<dyn std::error::Error>> {
    let temp_dir = TempDir::new()?;
    let wal_dir = temp_dir.path().join("wal");

    let mut child = Command::new(assert_cmd::cargo::cargo_bin!("procmond"))
        .arg("--wal-dir")
        .arg(&wal_dir)
        .arg("--log-level")
        .arg("error")
        // Nothing listens here: procmond creates the WAL directory before it tries to connect.
        .env(
            "DAEMONEYE_BROKER_SOCKET",
            temp_dir.path().join("broker.sock"),
        )
        .spawn()?;

    let deadline = Instant::now() + Duration::from_secs(30);
    while !wal_dir.is_dir() && Instant::now() < deadline && child.try_wait()?.is_none() {
        std::thread::sleep(Duration::from_millis(50));
    }
    let exited = child.try_wait()?;
    child.kill()?;
    child.wait()?;

    assert!(
        wal_dir.is_dir(),
        "procmond did not create {} (exited early: {exited:?})",
        wal_dir.display()
    );
    Ok(())
}

#[test]
fn refuses_a_wal_dir_another_instance_holds() -> Result<(), Box<dyn std::error::Error>> {
    let temp_dir = TempDir::new()?;
    // Holding the lock here stands in for a running procmond.
    let lock = std::fs::File::create(temp_dir.path().join("procmond.lock"))?;
    lock.try_lock()?;

    assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("procmond"))
        .arg("--wal-dir")
        .arg(temp_dir.path())
        .env(
            "DAEMONEYE_BROKER_SOCKET",
            temp_dir.path().join("broker.sock"),
        )
        .timeout(Duration::from_secs(30))
        .assert()
        .failure()
        .stderr(predicates::str::contains("already using"));
    Ok(())
}

#[test]
fn accepts_log_level() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("procmond"));
    cmd.arg("--log-level").arg("debug");

    // With no path flags procmond starts and keeps running until killed.
    let mut child = cmd.spawn()?;
    std::thread::sleep(Duration::from_millis(500));
    let exited = child.try_wait()?;
    child.kill()?;
    child.wait()?;
    assert!(exited.is_none(), "procmond exited early: {exited:?}");

    Ok(())
}

#[test]
fn accepts_collection_interval() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("procmond"));
    cmd.arg("--interval").arg("60");
    cmd.arg("--log-level").arg("error");

    // The command should start but we'll kill it quickly
    let mut child = cmd.spawn()?;
    std::thread::sleep(std::time::Duration::from_millis(100));
    child.kill()?;

    Ok(())
}
