//! Root provider abstraction layer.
//!
//! Replaces KernelSU-specific checks with a dispatcher that supports
//! KernelSU, Magisk, and APatch.  For Magisk and APatch the privilege-
//! escalation barrier is enforced by SELinux `neverallow` rules loaded
//! through the module's `sepolicy.rule` (all three module managers run
//! libselinux on `sepolicy.rule`).  At runtime we verify that SELinux is
//! in enforcing mode before allowing the network worker to start.

use anyhow::{Result, ensure};
use std::path::Path;
use std::sync::OnceLock;

/// Supported root providers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootKind {
    KernelSU,
    Magisk,
    APatch,
}

impl RootKind {
    pub fn name(&self) -> &'static str {
        match self {
            Self::KernelSU => "KernelSU",
            Self::Magisk => "Magisk",
            Self::APatch => "APatch",
        }
    }

    /// SELinux domain for the root-mode ADB service.
    pub fn root_context(&self) -> &'static str {
        match self {
            Self::KernelSU => "u:r:ksu:s0",
            Self::Magisk => "u:r:magisk:s0",
            Self::APatch => "u:r:apatch:s0",
        }
    }

    /// Extra PATH entry appended for root shells.
    pub fn bin_dir(&self) -> &'static str {
        match self {
            Self::KernelSU => "/data/adb/ksu/bin",
            Self::Magisk => "/data/adb/magisk",
            Self::APatch => "/data/adb/ap/bin",
        }
    }

    /// Interactive shell rc-file path (empty string = none).
    pub fn rc_file(&self) -> &'static str {
        match self {
            Self::KernelSU => "/data/adb/ksu/.ksurc",
            _ => "",
        }
    }
}

static ROOT_KIND: OnceLock<RootKind> = OnceLock::new();

/// Initialise the global root kind.  Must be called once at daemon startup
/// before any worker, service, or PTY process is spawned.
pub fn init(kind: RootKind) {
    let _ = ROOT_KIND.set(kind);
}

/// Get the globally initialised root kind.  Panics if `init` was not called.
pub fn kind() -> RootKind {
    *ROOT_KIND.get().expect("root::init() must be called before root::kind()")
}

/// Detect the active root provider from environment variables and filesystem
/// markers set by the respective module managers.
pub fn detect() -> Result<RootKind> {
    // KernelSU Manager sets KSU=true in module script environments and in
    // the post-fs-data execution context.
    if std::env::var("KSU").as_deref() == Ok("true") {
        return Ok(RootKind::KernelSU);
    }
    // APatch Manager sets APATCH=true and installs its daemon at /data/adb/apd.
    if std::env::var("APATCH").as_deref() == Ok("true") || Path::new("/data/adb/apd").exists() {
        return Ok(RootKind::APatch);
    }
    // Magisk Manager sets MAGISK_VER_CODE in module scripts and installs at
    // /data/adb/magisk.
    if std::env::var("MAGISK_VER_CODE").is_ok() || Path::new("/data/adb/magisk").exists() {
        return Ok(RootKind::Magisk);
    }
    anyhow::bail!(
        "Unsupported root environment: cannot detect KernelSU, Magisk, or APatch. \
         Ensure the module was installed through a supported root manager."
    )
}

/// Universal + provider-specific startup checks.
pub fn check() -> Result<()> {
    ensure!(unsafe { libc::geteuid() } == 0, "requires root");
    ensure!(
        super::ksu::property("ro.build.version.sdk")?.parse::<u32>()? >= 30,
        "requires Android 11+"
    );
    ensure!(cfg!(target_arch = "aarch64"), "requires ARM64");
    match kind() {
        RootKind::KernelSU => {
            // Full KSU driver + UAPI + NO_NEW_PRIVS probe.
            super::ksu::check()?;
        }
        RootKind::Magisk | RootKind::APatch => {
            // The SELinux neverallow rules in sepolicy.rule provide the
            // privilege-escalation barrier.  Verify enforcement is active.
            let enforcing = std::fs::read_to_string("/sys/fs/selinux/enforce")
                .map(|v| v.trim() == "1")
                .unwrap_or(false);
            ensure!(
                enforcing,
                "SELinux must be in enforcing mode for privilege isolation on {}",
                kind().name()
            );
        }
    }
    Ok(())
}

/// Provider-specific privilege-escalation prevention for the network worker.
///
/// - KernelSU: calls the `KSU_IOCTL_DISABLE_ESCAPE_TO_ROOT` ioctl on the
///   KSU driver fd, which sets an inescapable kernel flag on the calling
///   thread group.
/// - Magisk / APatch: the kernel MAC layer (SELinux) blocks `exec` of any
///   root domain for `altdb_net` via `neverallow altdb_net domain:process
///   transition;` and similar rules in `sepolicy.rule`.  We verify that
///   SELinux is enforcing and then set `PR_SET_NO_NEW_PRIVS` (already done
///   in `ksu::restrict_network`) as a userspace belt-and-braces measure.
pub fn prevent_escalation() -> Result<()> {
    match kind() {
        RootKind::KernelSU => super::ksu::prevent_escalation(),
        RootKind::Magisk | RootKind::APatch => {
            let enforcing = std::fs::read_to_string("/sys/fs/selinux/enforce")
                .map(|v| v.trim() == "1")
                .unwrap_or(false);
            ensure!(
                enforcing,
                "SELinux not enforcing; privilege isolation cannot be guaranteed"
            );
            Ok(())
        }
    }
}