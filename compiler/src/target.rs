//! Target descriptions (v0.6.4): the compiler's supported targets and how a
//! requested `--target` triple maps to an object format, linker path and
//! prebuilt runtime archive.
//!
//! Before this module, target selection was derived from host `cfg!` checks in
//! the CLI, code generator and linkers. `TargetSpec` makes the *host* (where
//! the compiler runs) and the *target* (what it produces) separate concepts:
//! the host only decides defaults and whether a produced binary can be
//! executed; everything else comes from the selected [`TargetSpec`].
//!
//! Supported targets are the two x86-64 targets shipped with the runtime:
//! `x86_64-unknown-linux-gnu` (ELF64, System V) and `x86_64-pc-windows-msvc`
//! (COFF/PE32+, Win64). Both may be produced from either host (cross-OS
//! compilation); `run`/`test` still require the host target because they
//! execute the produced binary. Other triples (macOS, aarch64) fail closed
//! with `E4020`.

use crate::obj::ObjectFormat;

/// Operating system a target produces binaries for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetOs {
    Linux,
    Windows,
}

/// Static description of one supported target triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetSpec {
    /// Canonical LLVM-style triple used in `.target` lines and link options.
    pub triple: &'static str,
    /// Target operating system.
    pub os: TargetOs,
    /// Relocatable object container format for this target.
    pub object_format: ObjectFormat,
}

pub const LINUX_X86_64_TRIPLE: &str = "x86_64-unknown-linux-gnu";
pub const WINDOWS_X86_64_TRIPLE: &str = "x86_64-pc-windows-msvc";

pub const LINUX_X86_64: TargetSpec = TargetSpec {
    triple: LINUX_X86_64_TRIPLE,
    os: TargetOs::Linux,
    object_format: ObjectFormat::Elf64,
};

pub const WINDOWS_X86_64: TargetSpec = TargetSpec {
    triple: WINDOWS_X86_64_TRIPLE,
    os: TargetOs::Windows,
    object_format: ObjectFormat::CoffX64,
};

/// Every supported target in deterministic display order.
pub const ALL_TARGETS: [TargetSpec; 2] = [LINUX_X86_64, WINDOWS_X86_64];

impl TargetSpec {
    /// Target produced when `--target` is omitted: the compiler host.
    pub fn host() -> Self {
        if cfg!(all(target_arch = "x86_64", target_os = "windows")) {
            WINDOWS_X86_64
        } else if cfg!(all(target_arch = "x86_64", target_os = "linux")) {
            LINUX_X86_64
        } else {
            // Unsupported hosts keep the historical fallback triple; explicit
            // builds fail closed with E4020 through the backend/linker checks.
            TargetSpec {
                triple: "unknown-unknown-unknown",
                os: TargetOs::Linux,
                object_format: ObjectFormat::Elf64,
            }
        }
    }

    /// Host triple (default target when `--target` is omitted).
    pub fn host_triple() -> &'static str {
        Self::host().triple
    }

    /// Parse a target triple into its specification. Unknown triples fail
    /// closed with `E4020`.
    pub fn parse(triple: &str) -> Result<Self, String> {
        match triple {
            LINUX_X86_64_TRIPLE => Ok(LINUX_X86_64),
            WINDOWS_X86_64_TRIPLE => Ok(WINDOWS_X86_64),
            other => Err(format!(
                "E4020: unsupported target `{other}`; supported targets are `{LINUX_X86_64_TRIPLE}` and `{WINDOWS_X86_64_TRIPLE}`"
            )),
        }
    }

    /// Resolve an optional `--target` value: `None` selects the host target.
    pub fn resolve(requested: Option<&str>) -> Result<Self, String> {
        match requested {
            Some(triple) => Self::parse(triple),
            None => Ok(Self::host()),
        }
    }

    /// True when this target is the compiler host.
    pub fn is_host(self) -> bool {
        self.triple == Self::host_triple()
    }

    /// True when this target produces Windows PE/COFF artifacts.
    pub fn is_windows(self) -> bool {
        matches!(self.os, TargetOs::Windows)
    }

    /// `runtime/platform/<dir>` directory name.
    pub fn platform_dir(self) -> &'static str {
        match self.os {
            TargetOs::Windows => "windows",
            TargetOs::Linux => "linux",
        }
    }

    /// Prebuilt runtime archive file name under `runtime/prebuilt/<triple>/`.
    pub fn archive_name(self) -> &'static str {
        match self.os {
            TargetOs::Windows => "tessrt.lib",
            TargetOs::Linux => "libtessrt.a",
        }
    }

    /// Shared-library extension for this target (cdylib/plugin outputs).
    pub fn library_ext(self) -> &'static str {
        match self.os {
            TargetOs::Windows => "dll",
            TargetOs::Linux => "so",
        }
    }

    /// Object-file extension without the leading dot.
    pub fn object_ext(self) -> &'static str {
        self.object_format.extension()
    }

    /// Default executable output: `foo.exe` on Windows targets, `foo` on
    /// Linux targets.
    pub fn output_path(self, stem: &std::path::Path) -> std::path::PathBuf {
        if self.is_windows() {
            stem.with_extension("exe")
        } else {
            stem.with_extension("")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both_supported_targets() {
        assert_eq!(TargetSpec::parse(LINUX_X86_64_TRIPLE).unwrap(), LINUX_X86_64);
        assert_eq!(
            TargetSpec::parse(WINDOWS_X86_64_TRIPLE).unwrap(),
            WINDOWS_X86_64
        );
        assert!(TargetSpec::parse("aarch64-apple-darwin")
            .unwrap_err()
            .starts_with("E4020:"));
    }

    #[test]
    fn target_descriptions_are_self_consistent() {
        assert_eq!(LINUX_X86_64.object_ext(), "o");
        assert_eq!(WINDOWS_X86_64.object_ext(), "obj");
        assert_eq!(LINUX_X86_64.archive_name(), "libtessrt.a");
        assert_eq!(WINDOWS_X86_64.archive_name(), "tessrt.lib");
        assert_eq!(LINUX_X86_64.platform_dir(), "linux");
        assert_eq!(WINDOWS_X86_64.platform_dir(), "windows");
        assert!(!LINUX_X86_64.is_windows());
        assert!(WINDOWS_X86_64.is_windows());
    }

    #[test]
    fn displays_supported_targets() {
        let listing = supported_targets_listing();
        assert!(listing.contains("x86_64-unknown-linux-gnu"));
        assert!(listing.contains("x86_64-pc-windows-msvc"));
        let host = TargetSpec::host();
        assert!(
            listing.contains(&format!(
                "{}  {}  [host]",
                host.triple,
                host.object_format.name()
            )),
            "host marker missing from listing:\n{listing}"
        );
    }
}

/// Deterministic `tessrc targets` listing: every supported triple with the
/// object format it produces and the host marker `[host]`.
pub fn supported_targets_listing() -> String {
    let mut out = String::new();
    for target in ALL_TARGETS {
        let marker = if target.is_host() { "  [host]" } else { "" };
        out.push_str(&format!(
            "{}  {}{marker}\n",
            target.triple,
            target.object_format.name()
        ));
    }
    out
}
