//! Root provider abstraction layer.
//!
//! Replaces KernelSU-specific checks with a dispatcher that supports
//! KernelSU, Magisk, and APatch.  For Magisk and APatch the privilege-
//! escalation barrier is SELinux default-deny: `sepolicy.rule` grants the
//! `altdb_net` worker only the socket operations it needs and nothing that
//! would let it change identity, exec another image, or gain capabilities.
//! KernelSU additionally has the inescapable kernel-side escape flag.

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

/// Get the globally initialised root kind.
///
/// `worker`, `service`, and `pty` are separate processes that inherit no
/// `root::init` call from the daemon, so this resolves lazily instead of
/// panicking. Panicking there killed the network worker the moment it tried
/// to enter its SELinux domain, which took the whole service down. Detection
/// uses environment markers first, then the filesystem, because the boot
/// script environment is not always inherited across the exec.
pub fn kind() -> RootKind {
    *ROOT_KIND.get_or_init(|| detect().unwrap_or_else(|_| fallback()))
}

/// Filesystem-only provider guess, used when neither `init` nor `detect` has
/// run. Every supported provider leaves one of these directories behind.
fn fallback() -> RootKind {
    if Path::new("/data/adb/ksu").exists() {
        RootKind::KernelSU
    } else if Path::new("/data/adb/apd").exists() || Path::new("/data/adb/ap").exists() {
        RootKind::APatch
    } else {
        RootKind::Magisk
    }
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
            // No provider-specific driver to probe: the barrier is SELinux
            // default-deny over `sepolicy.rule`, so there is nothing that can
            // fail here. A permissive device weakens the isolation but must
            // not block installation or startup, because some stock kernels
            // ship that way and the user cannot always change it.
            if !selinux_enforcing() {
                eprintln!(
                    "altdb: warning: SELinux is not enforcing; privilege isolation for the \
                     network worker is weakened on {}",
                    kind().name()
                );
            }
        }
    }
    Ok(())
}

/// Whether SELinux is currently in enforcing mode.
fn selinux_enforcing() -> bool {
    std::fs::read_to_string("/sys/fs/selinux/enforce")
        .map(|v| v.trim() == "1")
        .unwrap_or(false)
}

/// Provider-specific privilege-escalation prevention for the network worker.
///
/// - KernelSU: calls the `KSU_IOCTL_DISABLE_ESCAPE_TO_ROOT` ioctl on the
///   KSU driver fd, which sets an inescapable kernel flag on the calling
///   thread group.
/// - Magisk / APatch: SELinux default-deny confines `altdb_net`. The domain
///   is only granted the socket operations in `sepolicy.rule`, so it cannot
///   change identity, exec another image, or gain capabilities; there is no
///   driver call to make. `PR_SET_NO_NEW_PRIVS` (set by
///   `ksu::restrict_network`) adds a userspace belt-and-braces layer.
pub fn prevent_escalation() -> Result<()> {
    match kind() {
        RootKind::KernelSU => super::ksu::prevent_escalation(),
        RootKind::Magisk | RootKind::APatch => Ok(()),
    }
}