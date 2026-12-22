//! Structured Linux sandbox status report for `chrome://sandbox`-style diagnostics.
//!
//! Spec: Aux Engine SPEC §4 (OS sandboxes; transparent enforcement status).

use crate::{LandlockScope, Namespace, SandboxProfile, SeccompFilter};

/// Namespace isolation outcome on Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamespaceMode {
    /// All requested namespaces were unshared and ID maps were written.
    Full,
    /// Unprivileged user namespaces were unavailable; Landlock + seccomp-BPF enforce isolation instead.
    Fallback,
    /// Sandbox has not been applied yet in this process.
    NotApplied,
}

/// Landlock enforcement state reported in [`LinuxSandboxStatus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LandlockStatus {
    /// Kernel Landlock ABI version reported (`0` if unsupported).
    pub abi: u32,
    /// Requested Landlock scope.
    pub scope: LandlockScope,
    /// Whether Landlock restriction was applied to this process.
    pub enforced: bool,
}

/// Seccomp-BPF enforcement state reported in [`LinuxSandboxStatus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeccompStatus {
    /// Requested seccomp-BPF filter tier.
    pub filter: SeccompFilter,
    /// Whether the seccomp-BPF allowlist filter was installed.
    pub enforced: bool,
}

/// Snapshot of Linux sandbox layers applied to the current process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxSandboxStatus {
    /// Role profile requested.
    pub profile: SandboxProfile,
    /// Whether requested namespaces were isolated or fell back.
    pub namespace_mode: NamespaceMode,
    /// Namespaces successfully isolated in this process.
    pub isolated_namespaces: Vec<Namespace>,
    /// `PR_SET_DUMPABLE = 0` applied.
    pub non_dumpable: bool,
    /// `PR_SET_NO_NEW_PRIVS = 1` applied.
    pub no_new_privs: bool,
    /// Landlock layer state.
    pub landlock: LandlockStatus,
    /// Seccomp-BPF layer state.
    pub seccomp: SeccompStatus,
    /// Reason when falling back from full namespaces (`None` when full).
    pub fallback_reason: Option<String>,
}

impl LinuxSandboxStatus {
    /// Creates an initial unapplied status snapshot for `profile`.
    #[must_use]
    pub const fn initial(
        profile: SandboxProfile,
        landlock_scope: LandlockScope,
        seccomp_filter: SeccompFilter,
    ) -> Self {
        Self {
            profile,
            namespace_mode: NamespaceMode::NotApplied,
            isolated_namespaces: Vec::new(),
            non_dumpable: false,
            no_new_privs: false,
            landlock: LandlockStatus {
                abi: 0,
                scope: landlock_scope,
                enforced: false,
            },
            seccomp: SeccompStatus {
                filter: seccomp_filter,
                enforced: false,
            },
            fallback_reason: None,
        }
    }

    /// Returns `true` when the mandatory kernel confinement layers are enforced.
    ///
    /// On hosts that block unprivileged user namespaces, fallback mode still
    /// enforces `non_dumpable`, `no_new_privs`, Landlock, and seccomp-BPF.
    #[must_use]
    pub const fn is_confined(&self) -> bool {
        self.non_dumpable && self.no_new_privs && self.seccomp.enforced && self.landlock.enforced
    }

    /// Formats a `chrome://sandbox`-style plain-text status report.
    #[must_use]
    pub fn format_report(&self) -> String {
        let yes_no = |flag: bool| if flag { "yes" } else { "no" };
        let has_ns = |ns: Namespace| self.isolated_namespaces.contains(&ns);
        let overall = if self.is_confined() {
            "green"
        } else {
            "not-enforced"
        };
        let mut out = format!(
            "profile: {:?}\n\
             overall: {overall}\n\
             namespace_mode: {:?}\n\
             user_ns: {}\n\
             mount_ns: {}\n\
             net_ns: {}\n\
             pid_ns: {}\n\
             ipc_ns: {}\n\
             non_dumpable: {}\n\
             no_new_privs: {}\n\
             landlock_abi: {}\n\
             landlock_enforced: {}\n\
             seccomp_enforced: {}\n",
            self.profile,
            self.namespace_mode,
            yes_no(has_ns(Namespace::User)),
            yes_no(has_ns(Namespace::Mount)),
            yes_no(has_ns(Namespace::Network)),
            yes_no(has_ns(Namespace::Pid)),
            yes_no(has_ns(Namespace::Ipc)),
            yes_no(self.non_dumpable),
            yes_no(self.no_new_privs),
            self.landlock.abi,
            yes_no(self.landlock.enforced),
            yes_no(self.seccomp.enforced),
        );
        if let Some(reason) = &self.fallback_reason {
            out.push_str("fallback_reason: ");
            out.push_str(reason);
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{LinuxSandboxStatus, NamespaceMode};
    use crate::{LandlockScope, Namespace, SandboxProfile, SeccompFilter};

    #[test]
    fn status_report_reflects_green_and_fallback_states() {
        let mut status = LinuxSandboxStatus::initial(
            SandboxProfile::Renderer,
            LandlockScope::NoFilesystem,
            SeccompFilter::Strict,
        );
        assert!(!status.is_confined());
        assert!(status.format_report().contains("overall: not-enforced"));

        status.namespace_mode = NamespaceMode::Full;
        status.isolated_namespaces = vec![
            Namespace::User,
            Namespace::Mount,
            Namespace::Network,
            Namespace::Pid,
            Namespace::Ipc,
        ];
        status.non_dumpable = true;
        status.no_new_privs = true;
        status.landlock.abi = 5;
        status.landlock.enforced = true;
        status.seccomp.enforced = true;
        assert!(status.is_confined());
        let report = status.format_report();
        assert!(report.contains("overall: green"));
        assert!(report.contains("ipc_ns: yes"));
        assert!(report.contains("seccomp_enforced: yes"));

        status.namespace_mode = NamespaceMode::Fallback;
        status.isolated_namespaces.clear();
        status.fallback_reason = Some("EPERM on unshare(CLONE_NEWUSER)".to_owned());
        assert!(status.is_confined());
        assert!(report.contains("user_ns: yes"));
        assert!(status.format_report().contains("user_ns: no"));
        assert!(status.format_report().contains("fallback_reason: EPERM"));
    }
}
