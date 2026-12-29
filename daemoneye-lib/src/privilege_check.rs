//! Refuses a process that holds root or elevated authority.

/// The check that refused the process.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum PrivilegeError {
    #[error("the real user is root")]
    RealUser,
    #[error("the effective user is root")]
    EffectiveUser,
    #[error("the real group is root's")]
    RealGroup,
    #[error("the effective group is root's")]
    EffectiveGroup,
    #[error("a supplementary group is root's")]
    SupplementaryGroup,
    #[error("the process identity cannot be read: {0}")]
    Unreadable(String),
    #[error("the process is elevated")]
    Elevated,
    #[error("elevation cannot be determined: {0}")]
    ElevationUnknown(String),
}

/// The ids the decision is made over.
#[cfg(any(unix, test))]
#[derive(Debug, Clone)]
struct Identity {
    real_uid: u32,
    effective_uid: u32,
    real_gid: u32,
    effective_gid: u32,
    groups: Vec<u32>,
}

/// Refuse the current process if it holds root or elevated authority.
///
/// # Errors
///
/// Names the check that failed. An identity that cannot be read is also a refusal.
#[cfg(unix)]
pub fn check_current_process() -> Result<(), PrivilegeError> {
    check_identity(&read_identity()?)
}

/// Refuse the current process if it holds root or elevated authority.
///
/// # Errors
///
/// Refuses an elevated token, and a token whose elevation cannot be queried.
#[cfg(windows)]
pub fn check_current_process() -> Result<(), PrivilegeError> {
    check_elevation(token_privilege::is_elevated())
}

#[cfg(unix)]
fn read_identity() -> Result<Identity, PrivilegeError> {
    use rustix::process::{Gid, getegid, geteuid, getgid, getgroups, getuid};

    let groups = getgroups()
        .map_err(|error| PrivilegeError::Unreadable(format!("supplementary groups: {error}")))?;
    Ok(Identity {
        real_uid: getuid().as_raw(),
        effective_uid: geteuid().as_raw(),
        real_gid: getgid().as_raw(),
        effective_gid: getegid().as_raw(),
        groups: groups.into_iter().map(Gid::as_raw).collect(),
    })
}

#[cfg(any(unix, test))]
fn check_identity(identity: &Identity) -> Result<(), PrivilegeError> {
    let checks = [
        (identity.real_uid == 0, PrivilegeError::RealUser),
        (identity.effective_uid == 0, PrivilegeError::EffectiveUser),
        (identity.real_gid == 0, PrivilegeError::RealGroup),
        (identity.effective_gid == 0, PrivilegeError::EffectiveGroup),
        (
            identity.groups.contains(&0),
            PrivilegeError::SupplementaryGroup,
        ),
    ];
    checks
        .into_iter()
        .find_map(|(failed, error)| failed.then_some(error))
        .map_or(Ok(()), Err)
}

#[cfg(any(windows, test))]
fn check_elevation<E: std::fmt::Display>(elevated: Result<bool, E>) -> Result<(), PrivilegeError> {
    match elevated {
        Ok(false) => Ok(()),
        Ok(true) => Err(PrivilegeError::Elevated),
        Err(error) => Err(PrivilegeError::ElevationUnknown(error.to_string())),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn unprivileged() -> Identity {
        Identity {
            real_uid: 1000,
            effective_uid: 1000,
            real_gid: 1000,
            effective_gid: 1000,
            groups: vec![1000, 27],
        }
    }

    #[test]
    fn accepts_an_identity_with_no_root_id() {
        assert_eq!(check_identity(&unprivileged()), Ok(()));
    }

    #[test]
    fn refuses_each_root_id_by_name() {
        type Change = fn(&mut Identity);
        let cases: [(Change, PrivilegeError); 5] = [
            (|i| i.real_uid = 0, PrivilegeError::RealUser),
            (|i| i.effective_uid = 0, PrivilegeError::EffectiveUser),
            (|i| i.real_gid = 0, PrivilegeError::RealGroup),
            (|i| i.effective_gid = 0, PrivilegeError::EffectiveGroup),
            (|i| i.groups.push(0), PrivilegeError::SupplementaryGroup),
        ];
        for (change, expected) in cases {
            let mut identity = unprivileged();
            change(&mut identity);
            assert_eq!(check_identity(&identity), Err(expected));
        }
    }

    #[test]
    fn refuses_an_elevated_token_and_a_failed_query() {
        assert_eq!(check_elevation(Ok::<_, &str>(false)), Ok(()));
        assert_eq!(
            check_elevation(Ok::<_, &str>(true)),
            Err(PrivilegeError::Elevated)
        );
        assert_eq!(
            check_elevation(Err("denied")),
            Err(PrivilegeError::ElevationUnknown("denied".to_owned()))
        );
    }
}
