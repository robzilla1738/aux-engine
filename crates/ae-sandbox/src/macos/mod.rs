#![forbid(unsafe_code)]

//! macOS Seatbelt role policies, allowlist metrics, and host-side font broker.

pub mod font_broker;

use crate::{SandboxError, SandboxProfile, SandboxScope, profile_policy, seatbelt_profile};

/// Returns measured base `(allow ...)` rule counts for every macOS Seatbelt role.
#[must_use]
pub fn allowlist_counts() -> [(SandboxProfile, usize); 6] {
    [
        SandboxProfile::Renderer,
        SandboxProfile::Decoder,
        SandboxProfile::Network,
        SandboxProfile::Storage,
        SandboxProfile::Gpu,
        SandboxProfile::ExtensionHost,
    ]
    .map(|profile| {
        (
            profile,
            profile_policy::count_allow_rules(seatbelt_profile(profile)),
        )
    })
}

/// Renders and validates the Seatbelt profile text for `profile` with `scope`.
///
/// Only [`SandboxProfile::Network`] (cache directory) and
/// [`SandboxProfile::Storage`] (profile directory) accept a scoped read/write
/// directory; supplying one for any other role fails closed.
///
/// # Errors
/// Returns [`SandboxError::PolicyFailed`] if `scope` is invalid for `profile`
/// or the rendered policy fails validation.
pub fn render_role_profile(
    profile: SandboxProfile,
    scope: &SandboxScope,
) -> Result<String, SandboxError> {
    let base = seatbelt_profile(profile);
    let allows_dir = matches!(profile, SandboxProfile::Network | SandboxProfile::Storage);
    if scope.allowed_rw_dir.is_some() && !allows_dir {
        return Err(SandboxError::PolicyFailed(format!(
            "{profile:?} role does not permit a scoped filesystem directory"
        )));
    }
    if let Some(dir) = scope.allowed_rw_dir.as_deref()
        && let Some(home) = std::env::var_os("HOME")
    {
        let home_path = std::path::Path::new(&home);
        let canon_dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let canon_home =
            std::fs::canonicalize(home_path).unwrap_or_else(|_| home_path.to_path_buf());
        if home_path.starts_with(dir) || canon_home.starts_with(&canon_dir) {
            return Err(SandboxError::PolicyFailed(
                "scoped directory must not be `$HOME` or an ancestor of `$HOME`".into(),
            ));
        }
    }
    let rendered = profile_policy::render_scoped_profile(base, scope.allowed_rw_dir.as_deref())
        .map_err(SandboxError::PolicyFailed)?;
    profile_policy::validate_seatbelt_profile(&format!("{profile:?}"), &rendered)
        .map_err(SandboxError::PolicyFailed)?;
    Ok(rendered)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_home_and_home_ancestor_as_scoped_dir() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let home_path = std::path::PathBuf::from(home);
        let scope = SandboxScope {
            allowed_rw_dir: Some(home_path.clone()),
        };
        assert!(render_role_profile(SandboxProfile::Storage, &scope).is_err());

        if let Some(parent) = home_path.parent()
            && parent != std::path::Path::new("/")
        {
            let ancestor_scope = SandboxScope {
                allowed_rw_dir: Some(parent.to_path_buf()),
            };
            assert!(render_role_profile(SandboxProfile::Network, &ancestor_scope).is_err());
        }
    }
}
