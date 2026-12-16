//! Microsoft's Visual C++ runtime, which the 64-bit UT99 build needs.
//!
//! OldUnreal's 64-bit Windows build (469f) links against the Visual C++
//! runtime DLLs and its patch archive does not ship them; the 32-bit build
//! needs none of them. Without them the game only shows a Windows DLL error,
//! so the tab checks for them and offers Microsoft's installer.

use std::fmt;
use std::path::{Path, PathBuf};

/// The runtime DLLs the 64-bit build imports.
pub const DLLS: [&str; 3] = ["VCRUNTIME140.dll", "VCRUNTIME140_1.dll", "MSVCP140.dll"];

/// Whether any of [`DLLS`] is absent from `system_dir`.
#[must_use]
pub fn missing_in(system_dir: &Path) -> bool {
    DLLS.iter().any(|dll| !system_dir.join(dll).is_file())
}

/// The folder the 64-bit runtime is installed into: `%SystemRoot%\System32`
/// on Windows. The launcher is a 64-bit program, so Windows shows it the real
/// 64-bit folder there. `None` elsewhere, or when the variable is not set.
#[must_use]
pub fn system_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("SystemRoot").map(|root| PathBuf::from(root).join("System32"))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Why the runtime installer did not install the runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VcError {
    /// The player said no to the Windows permission prompt.
    Declined,
    /// The installer failed with this exit code (`None`: it had none).
    Failed(Option<i32>),
}

impl fmt::Display for VcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Declined => f.write_str(
                "the Visual C++ runtime wasn't installed: Windows asked for permission and it was declined",
            ),
            Self::Failed(Some(code)) => write!(
                f,
                "the Visual C++ runtime installer failed with code {code}"
            ),
            Self::Failed(None) => {
                f.write_str("the Visual C++ runtime installer stopped without an exit code")
            }
        }
    }
}

impl std::error::Error for VcError {}

/// What the installer's exit code means.
///
/// # Errors
///
/// [`VcError::Declined`] for 1602 (the permission prompt was declined),
/// [`VcError::Failed`] for any code other than 0, 3010 (installed, a restart
/// is wanted) and 1638 (a newer runtime is already installed).
pub fn outcome(exit_code: Option<i32>) -> Result<(), VcError> {
    match exit_code {
        Some(0 | 3010 | 1638) => Ok(()),
        Some(1602) => Err(VcError::Declined),
        other => Err(VcError::Failed(other)),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn all_present_is_not_missing() {
        let dir = tempfile::tempdir().unwrap();
        for dll in DLLS {
            fs::write(dir.path().join(dll), b"x").unwrap();
        }
        assert!(!missing_in(dir.path()));
    }

    #[test]
    fn one_absent_is_missing() {
        for absent in DLLS {
            let dir = tempfile::tempdir().unwrap();
            for dll in DLLS.iter().filter(|d| **d != absent) {
                fs::write(dir.path().join(dll), b"x").unwrap();
            }
            assert!(missing_in(dir.path()), "{absent} absent");
        }
    }

    #[test]
    fn absent_folder_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(missing_in(&dir.path().join("System32")));
    }

    #[test]
    fn installer_exit_codes() {
        assert_eq!(outcome(Some(0)), Ok(()));
        assert_eq!(outcome(Some(3010)), Ok(()));
        assert_eq!(outcome(Some(1638)), Ok(()));
        assert_eq!(outcome(Some(1602)), Err(VcError::Declined));
        assert_eq!(outcome(Some(1603)), Err(VcError::Failed(Some(1603))));
        assert_eq!(outcome(None), Err(VcError::Failed(None)));
        assert!(VcError::Failed(Some(1603)).to_string().contains("1603"));
    }
}
