use insta::assert_snapshot;
use std::process::Command;

/// Whether the tests run as root, which the CLI refuses on Unix. Asked of the OS, not of the check under test.
fn runs_as_root() -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Ok(tempfile::tempdir()?.path().metadata()?.uid() == 0)
    }
    #[cfg(not(unix))]
    {
        Ok(false)
    }
}

/// Whether the CLI would refuse this test process, which covers a root group as well as uid 0.
fn is_refused() -> bool {
    #[cfg(unix)]
    {
        daemoneye_lib::privilege_check::check_current_process().is_err()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

#[test]
fn prints_expected_greeting() -> Result<(), Box<dyn std::error::Error>> {
    use tempfile::tempdir;

    if is_refused() {
        return Ok(());
    }
    let temp_dir = tempdir()?;
    let db_path = temp_dir.path().join("test.db");
    // The CLI opens an existing store and never creates one.
    drop(daemoneye_lib::storage::DatabaseManager::new(&db_path)?);

    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("daemoneye-cli"));
    cmd.arg("--database").arg(&db_path);

    let output = cmd.output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        eprintln!("Command failed with stderr: {stderr}");
    }
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_snapshot!("daemoneye-cli_greeting", stdout);
    Ok(())
}

#[test]
fn reports_a_missing_store_and_creates_nothing() -> Result<(), Box<dyn std::error::Error>> {
    if is_refused() {
        return Ok(());
    }
    let temp_dir = tempfile::tempdir()?;
    let db_path = temp_dir.path().join("missing.db");

    let output = Command::new(assert_cmd::cargo::cargo_bin!("daemoneye-cli"))
        .arg("--database")
        .arg(&db_path)
        .output()?;

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("NotFound"), "stderr: {stderr}");
    assert_eq!(std::fs::read_dir(temp_dir.path())?.count(), 0);
    Ok(())
}

#[test]
fn refuses_to_run_as_root() -> Result<(), Box<dyn std::error::Error>> {
    // Does real work only when the tests themselves run as root.
    if !runs_as_root()? {
        return Ok(());
    }
    let temp_dir = tempfile::tempdir()?;
    let output = Command::new(assert_cmd::cargo::cargo_bin!("daemoneye-cli"))
        .arg("--database")
        .arg(temp_dir.path().join("test.db"))
        .output()?;

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("not root"), "stderr: {stderr}");
    assert_eq!(std::fs::read_dir(temp_dir.path())?.count(), 0);
    Ok(())
}
