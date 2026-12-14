//! Whether this is WSL, and where the Windows side's `tern-db.exe` is, for the things only Windows can do from there
//! (the Azure CLI's sign-in, Windows Credential Manager).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// WSL: the override says so, else the distribution variable or the interop registration does.
pub fn is_wsl(over: Option<&str>, distro: Option<&str>, interop: bool) -> bool {
	match over.map(str::trim) {
		Some("1" | "true" | "yes") => true,
		Some("0" | "false" | "no") => false,
		_ => cfg!(target_os = "linux") && (distro.is_some_and(|d| !d.is_empty()) || interop),
	}
}

/// Whether this process runs in WSL. `TERN_DB_WSL=1|0` overrides the detection (for tests and odd setups).
pub fn detect() -> bool {
	let interop = Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists()
		|| Path::new("/proc/sys/fs/binfmt_misc/WSLInterop-late").exists();
	is_wsl(std::env::var("TERN_DB_WSL").ok().as_deref(), std::env::var("WSL_DISTRO_NAME").ok().as_deref(), interop)
}

/// `cmd.spawn()`, retried briefly on Linux's ETXTBSY: an executable written a moment ago stays "busy" while a process
/// forked meanwhile by another thread still holds its write handle (the stub helpers in the tests hit this).
pub fn spawn(cmd: &mut std::process::Command) -> std::io::Result<std::process::Child> {
	let mut tries = 0;
	loop {
		match cmd.spawn() {
			Err(e) if cfg!(target_os = "linux") && e.raw_os_error() == Some(26) && tries < 20 => {
				tries += 1;
				std::thread::sleep(std::time::Duration::from_millis(10));
			}
			r => return r,
		}
	}
}

/// The Windows `tern-db.exe` to ask for what only Windows can do: `TERN_DB_WINDOWS_HELPER` (a /mnt/c path, set by the
/// Tern plugin), else `tern-db.exe` on PATH (WSL appends the Windows PATH). `Err` says why there is none.
pub fn windows_helper() -> Result<OsString, String> {
	helper_in(std::env::var_os("TERN_DB_WINDOWS_HELPER"), std::env::var_os("PATH"))
}

fn helper_in(set: Option<OsString>, path: Option<OsString>) -> Result<OsString, String> {
	if let Some(set) = set.filter(|v| !v.is_empty()) {
		return if Path::new(&set).is_file() {
			Ok(set)
		} else {
			Err(format!("TERN_DB_WINDOWS_HELPER points to {}, which is not there", set.to_string_lossy()))
		};
	}
	let found: Option<PathBuf> = path
		.iter()
		.flat_map(std::env::split_paths)
		.map(|dir| dir.join("tern-db.exe"))
		.find(|candidate| candidate.is_file());
	found.map(PathBuf::into_os_string).ok_or_else(|| {
		"there is no Windows tern-db.exe to use (the Tern plugin installs it; or put it on PATH, or set TERN_DB_WINDOWS_HELPER)"
			.to_owned()
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn wsl_is_the_override_or_the_distribution_or_the_interop_registration() {
		assert!(is_wsl(Some("1"), None, false));
		assert!(!is_wsl(Some("0"), Some("Ubuntu"), true));
		if cfg!(target_os = "linux") {
			assert!(is_wsl(None, Some("Ubuntu"), false));
			assert!(is_wsl(None, None, true));
			assert!(!is_wsl(None, Some(""), false));
			assert!(!is_wsl(None, None, false));
		}
	}

	#[test]
	fn the_helper_is_the_variable_then_the_path() {
		let dir = std::env::temp_dir().join(format!("tern-db-helper-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let exe = dir.join("tern-db.exe");
		std::fs::write(&exe, "").unwrap();
		let other = dir.join("other.exe");
		std::fs::write(&other, "").unwrap();
		// The variable wins, and must name a file.
		assert_eq!(helper_in(Some(other.clone().into()), Some(dir.clone().into())).unwrap(), other.as_os_str());
		let missing = helper_in(Some(dir.join("nope.exe").into()), Some(dir.clone().into())).unwrap_err();
		assert!(missing.contains("TERN_DB_WINDOWS_HELPER") && missing.contains("not there"), "{missing}");
		// Else the first PATH directory that holds tern-db.exe.
		let path = std::env::join_paths([PathBuf::from("/nonexistent"), dir.clone()]).unwrap();
		assert_eq!(helper_in(None, Some(path)).unwrap(), exe.as_os_str());
		assert_eq!(helper_in(Some("".into()), Some(dir.clone().into())).unwrap(), exe.as_os_str());
		let none = helper_in(None, Some("/nonexistent".into())).unwrap_err();
		assert!(none.contains("no Windows tern-db.exe") && none.contains("TERN_DB_WINDOWS_HELPER"), "{none}");
		let _ = std::fs::remove_dir_all(&dir);
	}
}
