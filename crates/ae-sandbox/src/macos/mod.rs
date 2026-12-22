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
    let rendered = profile_policy::render_scoped_profile(base, scope.allowed_rw_dir.as_deref())
        .map_err(SandboxError::PolicyFailed)?;
    profile_policy::validate_seatbelt_profile(&format!("{profile:?}"), &rendered)
        .map_err(SandboxError::PolicyFailed)?;
    Ok(rendered)
}
