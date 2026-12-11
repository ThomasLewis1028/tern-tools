//! Where tern-db keeps what it writes: state (history, layout, preferences) and data (consoles).

use std::path::{Path, PathBuf};

/// `$XDG_STATE_HOME/tern-db` (default `~/.local/state/tern-db`; on Windows `%LOCALAPPDATA%\tern-db`, DEC-035).
pub fn state_dir() -> PathBuf {
	state_dir_from(env_path("XDG_STATE_HOME"), home())
}

/// `$XDG_DATA_HOME/tern-db` (default `~/.local/share/tern-db`; on Windows `%LOCALAPPDATA%\tern-db`).
pub fn data_dir() -> PathBuf {
	data_dir_from(env_path("XDG_DATA_HOME"), home())
}

/// The user's home directory: `$HOME`, and on Windows the profile folder (`%USERPROFILE%`).
pub fn home() -> Option<PathBuf> {
	#[cfg(windows)]
	{
		dirs::home_dir()
	}
	#[cfg(not(windows))]
	{
		env_path("HOME")
	}
}

fn env_path(name: &str) -> Option<PathBuf> {
	std::env::var_os(name).map(PathBuf::from)
}

fn base(xdg: Option<PathBuf>, home: Option<PathBuf>, fallback: &[&str]) -> PathBuf {
	xdg.filter(|p| p.is_absolute())
		.or_else(|| platform_default(home, fallback))
		.unwrap_or_else(|| fallback.iter().collect::<PathBuf>())
		.join("tern-db")
}

#[cfg(not(windows))]
fn platform_default(home: Option<PathBuf>, fallback: &[&str]) -> Option<PathBuf> {
	home.map(|h| fallback.iter().fold(h, |p, s| p.join(s)))
}

/// Windows keeps state and data under the local application data folder, which is the user's own (not roamed).
#[cfg(windows)]
fn platform_default(_home: Option<PathBuf>, _fallback: &[&str]) -> Option<PathBuf> {
	dirs::data_local_dir()
}

pub(crate) fn state_dir_from(xdg: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
	base(xdg, home, &[".local", "state"])
}

pub(crate) fn data_dir_from(xdg: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
	base(xdg, home, &[".local", "share"])
}

/// A name that is the same for the same connection in every run, readable, and unique even when two connection names
/// sanitise alike: `test-rw-1cda0620`. It names the connection's history, layout and console files and is its
/// [`crate::registry::ConnId`].
pub fn slug(connection: &str) -> String {
	let mut readable = String::new();
	for c in connection.chars() {
		let c = if c.is_ascii_alphanumeric() || c == '_' { c.to_ascii_lowercase() } else { '-' };
		if c != '-' || !readable.ends_with('-') {
			readable.push(c);
		}
	}
	let readable = readable.trim_matches('-');
	// FNV-1a over the exact name: stable across runs and platforms.
	let mut h: u64 = 0xcbf2_9ce4_8422_2325;
	for b in connection.bytes() {
		h ^= u64::from(b);
		h = h.wrapping_mul(0x0100_0000_01b3);
	}
	format!("{}-{:08x}", if readable.is_empty() { "connection" } else { readable }, h & 0xffff_ffff)
}

/// Creates `dir` (and parents) readable by this user only. On Windows the folders are under the user's profile, whose
/// ACL already keeps other users out, so nothing more is set (DEC-035).
pub fn private_dir(dir: &Path) -> std::io::Result<()> {
	#[cfg(unix)]
	{
		use std::os::unix::fs::DirBuilderExt;
		std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
	}
	#[cfg(not(unix))]
	{
		std::fs::create_dir_all(dir)
	}
}

/// Writes `text` to `target` through the temporary file `tmp` (in the same directory): flushed, then renamed over the
/// target, so a reader never sees half a file. A new file is private to the user (mode 0600 on Unix); an existing one
/// keeps its permissions.
pub fn replace_file(tmp: &Path, target: &Path, text: &str) -> std::io::Result<()> {
	use std::io::Write;
	let result = (|| {
		let mut o = std::fs::OpenOptions::new();
		o.write(true).create(true).truncate(true);
		#[cfg(unix)]
		{
			use std::os::unix::fs::OpenOptionsExt;
			o.mode(0o600);
		}
		let mut f = o.open(tmp)?;
		f.write_all(text.as_bytes())?;
		f.sync_all()?;
		#[cfg(unix)]
		if let Ok(old) = std::fs::metadata(target) {
			use std::os::unix::fs::PermissionsExt;
			std::fs::set_permissions(tmp, std::fs::Permissions::from_mode(old.permissions().mode() & 0o7777))?;
		}
		std::fs::rename(tmp, target)
	})();
	if result.is_err() {
		let _ = std::fs::remove_file(tmp);
	}
	result
}

#[cfg(test)]
mod tests {
	use super::*;

	#[cfg(unix)]
	#[test]
	fn xdg_wins_when_absolute_and_home_is_the_fallback() {
		let home = Some(PathBuf::from("/home/u"));
		assert_eq!(state_dir_from(Some("/x/state".into()), home.clone()), PathBuf::from("/x/state/tern-db"));
		assert_eq!(data_dir_from(Some("relative".into()), home.clone()), PathBuf::from("/home/u/.local/share/tern-db"));
		assert_eq!(data_dir_from(None, home), PathBuf::from("/home/u/.local/share/tern-db"));
	}

	#[test]
	fn slugs_are_readable_and_stay_apart() {
		let a = slug("klods (ds1)");
		assert!(a.starts_with("klods-ds1-"), "{a}");
		assert_eq!(a, slug("klods (ds1)"));
		assert_ne!(slug("a b"), slug("a-b"));
		assert!(slug("???").starts_with("connection-"));
	}
}
