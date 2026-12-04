#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompanionLocation {
    InstalledLibexec,
    BuildSibling,
    SourceScript,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Companion {
    pub path: PathBuf,
    pub location: CompanionLocation,
}

fn executable_file(path: &Path) -> io::Result<()> {
    let metadata = fs::metadata(path)?;
    #[cfg(unix)]
    let executable = metadata.permissions().mode() & 0o111 != 0;
    #[cfg(windows)]
    let executable = path
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
    if !metadata.is_file() || !executable {
        return Err(io::Error::other("component is not an executable file"));
    }
    Ok(())
}

/// Resolve a private component relative to the running executable. Installed
/// layouts never depend on the current directory or a source checkout.
pub fn companion(name: &str) -> io::Result<Companion> {
    let current = std::env::current_exe()?;
    let bin = current
        .parent()
        .ok_or_else(|| io::Error::other("Current executable has no parent"))?;
    #[cfg(windows)]
    let component: &Path = &Path::new(name).with_extension("exe");
    #[cfg(not(windows))]
    let component = Path::new(name);
    let installed = bin.join("../libexec/gui2tui").join(component);
    if bin.file_name().is_some_and(|directory| directory == "bin")
        && (!cfg!(windows) || installed.is_file())
    {
        executable_file(&installed)?;
        return Ok(Companion {
            path: installed,
            location: CompanionLocation::InstalledLibexec,
        });
    }
    let sibling = bin.join(component);
    if executable_file(&sibling).is_ok() {
        return Ok(Companion {
            path: sibling,
            location: CompanionLocation::BuildSibling,
        });
    }
    // Developer builds place binaries in target/{debug,release} and retain
    // the bounded shell helper in scripts. A packaged user-prefix install is
    // resolved above and never reaches this fallback.
    #[cfg(not(windows))]
    if let Some(target_dir) = bin.parent()
        && let Some(project_dir) = target_dir.parent()
    {
        let path = project_dir.join("scripts").join(name);
        if executable_file(&path).is_ok() {
            return Ok(Companion {
                path,
                location: CompanionLocation::SourceScript,
            });
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("Required internal component '{name}' is missing or not executable"),
    ))
}

pub fn current_executable_is_usable() -> io::Result<()> {
    executable_file(&std::env::current_exe()?)
}

/// A user-prefix install created by the bundled installer carries this private
/// marker for exact-file uninstall. Developer and manually extracted layouts
/// intentionally return `None`.
pub fn user_install_manifest() -> io::Result<Option<PathBuf>> {
    let current = std::env::current_exe()?;
    let Some(bin) = current.parent() else {
        return Ok(None);
    };
    let Some(prefix) = bin.parent() else {
        return Ok(None);
    };
    let path = prefix.join("libexec/gui2tui/install-manifest-v1");
    #[cfg(unix)]
    match fs::symlink_metadata(&path) {
        Ok(metadata)
            if metadata.is_file()
                && metadata.uid() == rustix::process::geteuid().as_raw()
                && metadata.nlink() == 1
                && metadata.mode() & 0o777 == 0o600 =>
        {
            Ok(Some(path))
        }
        Ok(_) => Err(io::Error::other(
            "User installation manifest is not a private current-user regular file",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
    #[cfg(windows)]
    match crate::runtime::windows_files::verify_private_file(&path) {
        Ok(()) => Ok(Some(path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn config_path_from(xdg: Option<PathBuf>, home: Option<PathBuf>) -> io::Result<PathBuf> {
    let base = match xdg.filter(|p| p.is_absolute()) {
        Some(base) => base,
        None => home
            .filter(|p| p.is_absolute())
            .ok_or_else(|| io::Error::other("Set HOME or an absolute XDG_CONFIG_HOME"))?
            .join(".config"),
    };
    Ok(base.join("gui2tui/config.toml"))
}

#[cfg(not(windows))]
pub fn config_path() -> io::Result<PathBuf> {
    config_path_from(
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
    )
}

#[cfg(unix)]
pub fn verify_private_directory(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::other(
            "Runtime directory must be owned by the current user, not a symlink, and mode 0700",
        ));
    }
    Ok(())
}

/// XDG is preferred; a missing XDG runtime is normal in SSH sessions.
/// An explicitly unsafe XDG path is rejected, not silently bypassed.
#[cfg(unix)]
pub fn runtime_dir() -> io::Result<PathBuf> {
    let root = if let Some(base) = std::env::var_os("XDG_RUNTIME_DIR") {
        let base = PathBuf::from(base);
        if !base.is_absolute() {
            return Err(io::Error::other("XDG_RUNTIME_DIR must be absolute"));
        }
        verify_private_directory(&base)?;
        base.join("gui2tui")
    } else {
        std::env::temp_dir().join(format!(
            "gui2tui-runtime-{}",
            rustix::process::geteuid().as_raw()
        ))
    };
    match fs::DirBuilder::new().mode(0o700).create(&root) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    verify_private_directory(&root)?;
    Ok(root)
}

#[cfg(windows)]
fn local_app_data() -> io::Result<PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, ptr, slice};
    use windows_sys::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath},
    };

    let mut buffer = ptr::null_mut();
    // A null token asks for the current user's local application data.
    let status =
        unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, ptr::null_mut(), &mut buffer) };
    if status < 0 || buffer.is_null() {
        if !buffer.is_null() {
            unsafe { CoTaskMemFree(buffer.cast()) };
        }
        return Err(io::Error::other(format!(
            "Cannot locate the current user's LocalAppData (HRESULT {status:#010x})"
        )));
    }
    // On success the Shell returns a NUL-terminated UTF-16 path owned by us.
    let mut length = 0;
    unsafe {
        while *buffer.add(length) != 0 {
            length += 1;
        }
    }
    let path = PathBuf::from(OsString::from_wide(unsafe {
        slice::from_raw_parts(buffer, length)
    }));
    unsafe { CoTaskMemFree(buffer.cast()) };
    if !path.is_absolute() {
        return Err(io::Error::other("LocalAppData must be an absolute path"));
    }
    Ok(path)
}

#[cfg(windows)]
pub fn config_path() -> io::Result<PathBuf> {
    Ok(local_app_data()?.join("gui2tui").join("config.toml"))
}

#[cfg(windows)]
pub fn verify_private_directory(path: &Path) -> io::Result<()> {
    crate::runtime::windows_files::verify_private_dir(path)
}

#[cfg(windows)]
pub fn runtime_dir() -> io::Result<PathBuf> {
    let application = local_app_data()?.join("gui2tui");
    crate::runtime::windows_files::create_private_dir(&application)?;
    let runtime = application.join("runtime");
    crate::runtime::windows_files::create_private_dir(&runtime)?;
    Ok(runtime)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn xdg_paths_override_home_and_relative_xdg_is_ignored() {
        assert_eq!(
            config_path_from(Some("/xdg".into()), Some("/home/test".into())).unwrap(),
            PathBuf::from("/xdg/gui2tui/config.toml")
        );
        assert_eq!(
            config_path_from(Some("relative".into()), Some("/home/test".into())).unwrap(),
            PathBuf::from("/home/test/.config/gui2tui/config.toml")
        );
        assert!(config_path_from(None, None).is_err());
    }
    #[test]
    fn runtime_rejects_symlink_and_public_directory() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir().unwrap();
        let link = temp.path().join("link");
        symlink(temp.path(), &link).unwrap();
        assert!(verify_private_directory(&link).is_err());
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(verify_private_directory(temp.path()).is_err());
    }
}
