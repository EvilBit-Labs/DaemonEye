#![allow(clippy::expect_used, clippy::unwrap_used)]

use insta::assert_snapshot;
use std::process::Command;
use tempfile::TempDir;

/// Whether this test process is root or elevated. Asked of the OS, not of the check under test.
fn runs_privileged() -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        TempDir::new().unwrap().path().metadata().unwrap().uid() == 0
    }
    #[cfg(windows)]
    {
        token_privilege::is_elevated().unwrap()
    }
}

#[test]
fn prints_expected_greeting() -> Result<(), Box<dyn std::error::Error>> {
    let temp_dir = TempDir::new()?;
    let db_path = temp_dir.path().join("test.db");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("daemoneye-agent"));
    cmd.env("DAEMONEYE_AGENT_DATABASE__PATH", db_path.to_str().unwrap());
    // Enable test mode so the agent exits immediately after startup banner.
    cmd.env("DAEMONEYE_AGENT_TEST_MODE", "1");

    let output = cmd.output()?;
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("daemoneye-agent_greeting", stdout);
    Ok(())
}

#[test]
fn shows_help() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("daemoneye-agent"));
    cmd.arg("--help");

    let output = cmd.output()?;
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);

    // Demonstrate idiomatic with_settings! macro approach
    insta::with_settings!({
        filters => vec![
            // Normalize executable name: remove .exe extension on Windows
            (r"\bdaemoneye-agent\.exe\b", "daemoneye-agent"),
        ]
    }, {
        assert_snapshot!("daemoneye-agent_help", stdout.as_ref());
    });

    Ok(())
}

#[test]
fn shows_version() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("daemoneye-agent"));
    cmd.arg("--version");

    let output = cmd.output()?;
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("daemoneye-agent_version", stdout);
    Ok(())
}

#[test]
fn accepts_database_path() -> Result<(), Box<dyn std::error::Error>> {
    let temp_dir = TempDir::new()?;
    let db_path = temp_dir.path().join("test.db");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("daemoneye-agent"));
    cmd.arg("--database").arg(&db_path);
    cmd.arg("--log-level").arg("error");
    cmd.env("DAEMONEYE_AGENT_TEST_MODE", "1");

    // The test mode should exit before database initialization
    let output = cmd.output()?;
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("daemoneye-agent_database_path", stdout);
    Ok(())
}

#[test]
fn accepts_log_level() -> Result<(), Box<dyn std::error::Error>> {
    let temp_dir = TempDir::new()?;
    let db_path = temp_dir.path().join("test.db");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("daemoneye-agent"));
    cmd.arg("--database").arg(&db_path);
    cmd.arg("--log-level").arg("debug");
    cmd.env("DAEMONEYE_AGENT_TEST_MODE", "1");

    // The test mode should exit before database initialization
    let output = cmd.output()?;
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("daemoneye-agent_log_level", stdout);
    Ok(())
}

#[test]
fn handles_missing_database_gracefully() -> Result<(), Box<dyn std::error::Error>> {
    // A privileged run is refused before it reaches the database.
    // The agent's own check, so a root group skips this as well as uid 0.
    if daemoneye_lib::privilege_check::check_current_process().is_err() {
        return Ok(());
    }

    let temp_dir = TempDir::new()?;
    let db_path = temp_dir.path().join("nonexistent").join("test.db");

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("daemoneye-agent"));
    cmd.arg("--database").arg(&db_path);
    cmd.arg("--log-level").arg("error");
    // Don't set test mode so it will try to initialize the database
    // cmd.env("DAEMONEYE_AGENT_TEST_MODE", "1");

    // Should fail due to missing directory
    let output = cmd.output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);

    // Use insta settings to normalize the temporary directory path
    insta::with_settings!({
        filters => vec![
            // Normalize macOS temporary directory paths
            (r"/var/folders/[^/]+/[^/]+/[^/]+/[^/]+/nonexistent", "/tmp/<TEMP>/nonexistent"),
            // Normalize Unix/Linux temporary directory paths
            (r"/tmp/\.[^/]+/nonexistent", "/tmp/<TEMP>/nonexistent"),
            // Normalize Windows temporary directory paths (forward slashes) - AppData/Local/Temp
            (r"C:/Users/[^/]+/AppData/Local/Temp/[^/]+/nonexistent", "/tmp/<TEMP>/nonexistent"),
            // Normalize Windows temporary directory paths (backslashes) - AppData/Local/Temp
            (r"C:\\Users\\[^\\]+\\AppData\\Local\\Temp\\[^\\]+\\nonexistent", "/tmp/<TEMP>/nonexistent"),
            // Windows system TEMP directory patterns
            (r"C:/Windows/Temp/[^/]+/nonexistent", "/tmp/<TEMP>/nonexistent"),
            (r"C:\\Windows\\Temp\\[^\\]+\\nonexistent", "/tmp/<TEMP>/nonexistent"),
            // Generic Windows temp patterns with different drive letters
            (r"[A-Z]:/temp/[^/]+/nonexistent", "/tmp/<TEMP>/nonexistent"),
            (r"[A-Z]:\\temp\\[^\\]+\\nonexistent", "/tmp/<TEMP>/nonexistent"),
            // Generic Windows Users temp patterns
            (r"[A-Z]:/Users/[^/]+/AppData/Local/Temp/[^/]+/nonexistent", "/tmp/<TEMP>/nonexistent"),
            (r"[A-Z]:\\Users\\[^\\]+\\AppData\\Local\\Temp\\[^\\]+\\nonexistent", "/tmp/<TEMP>/nonexistent"),
        ]
    }, {
        assert_snapshot!("daemoneye-agent_missing_database", stderr.as_ref());
    });
    Ok(())
}

/// Starts the agent against a database directory that does not exist and returns stderr.
/// The agent names the path it tried to open and exits before anything else starts.
fn stderr_for_missing_database(
    env_dir: &std::path::Path,
    flag_dir: Option<&std::path::Path>,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut cmd = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("daemoneye-agent"));
    cmd.env("DAEMONEYE_AGENT_DATABASE__PATH", env_dir.join("test.db"))
        .env_remove("DAEMONEYE_AGENT_TEST_MODE")
        // A startup that found a usable path would run until killed.
        .timeout(std::time::Duration::from_secs(60));
    if let Some(dir) = flag_dir {
        cmd.arg("--database").arg(dir.join("test.db"));
    }
    let output = cmd.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    Ok(stderr)
}

#[test]
fn opens_configured_database_path_when_flag_is_absent() -> Result<(), Box<dyn std::error::Error>> {
    // A privileged run is refused before it reaches the database.
    if daemoneye_lib::privilege_check::check_current_process().is_err() {
        return Ok(());
    }
    let temp_dir = TempDir::new()?;
    let env_dir = temp_dir.path().join("from-env");

    let stderr = stderr_for_missing_database(&env_dir, None)?;

    assert!(stderr.contains("from-env"), "stderr: {stderr}");
    assert!(stderr.contains("does not exist"), "stderr: {stderr}");
    Ok(())
}

#[test]
fn database_flag_overrides_configured_path() -> Result<(), Box<dyn std::error::Error>> {
    if daemoneye_lib::privilege_check::check_current_process().is_err() {
        return Ok(());
    }
    let temp_dir = TempDir::new()?;
    let env_dir = temp_dir.path().join("from-env");
    let flag_dir = temp_dir.path().join("from-flag");

    let stderr = stderr_for_missing_database(&env_dir, Some(&flag_dir))?;

    assert!(stderr.contains("from-flag"), "stderr: {stderr}");
    assert!(!stderr.contains("from-env"), "stderr: {stderr}");
    Ok(())
}

#[test]
fn rejects_traversal_in_database_flag() -> Result<(), Box<dyn std::error::Error>> {
    if daemoneye_lib::privilege_check::check_current_process().is_err() {
        return Ok(());
    }
    let temp_dir = TempDir::new()?;
    let flag_dir = temp_dir.path().join("a").join("..").join("from-flag");

    let stderr = stderr_for_missing_database(&temp_dir.path().join("from-env"), Some(&flag_dir))?;

    assert!(stderr.contains("database.path"), "stderr: {stderr}");
    assert!(stderr.contains("from-flag"), "stderr: {stderr}");
    Ok(())
}

#[test]
fn refuses_privileged_startup() -> Result<(), Box<dyn std::error::Error>> {
    // Does real work only when the tests themselves run as root or elevated.
    if !runs_privileged() {
        return Ok(());
    }
    let temp_dir = TempDir::new()?;
    let output = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("daemoneye-agent"))
        .arg("--database")
        .arg(temp_dir.path().join("test.db"))
        .env_remove("DAEMONEYE_AGENT_TEST_MODE")
        // An accepted startup would run until killed.
        .timeout(std::time::Duration::from_secs(60))
        .output()?;

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("non-root account"), "stderr: {stderr}");
    let check = if cfg!(windows) {
        "the process is elevated"
    } else {
        "the real user is root"
    };
    assert!(stderr.contains(check), "stderr: {stderr}");
    assert_eq!(std::fs::read_dir(temp_dir.path())?.count(), 0);
    Ok(())
}
