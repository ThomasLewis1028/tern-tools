//! The `Host` aliases of an OpenSSH client configuration, for the "Where" select of the add form.
//!
//! Only names are read: an alias is whatever follows `Host` that is not a pattern. Wildcard patterns (`*`, `?`) and
//! negations (`!`) are skipped, `Match` blocks are ignored, and `Include` is followed (globs, `~`, relative to the
//! directory of the configuration).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// How deep `Include` may nest, as in OpenSSH.
const MAX_DEPTH: usize = 16;

/// The client configuration: `$TERN_DB_SSH_CONFIG` (for tests and unusual setups), else `~/.ssh/config`.
pub fn default_path() -> PathBuf {
	if let Some(p) = std::env::var_os("TERN_DB_SSH_CONFIG").filter(|p| !p.is_empty()) {
		return PathBuf::from(p);
	}
	crate::paths::home().map_or_else(|| PathBuf::from(".ssh/config"), |h| h.join(".ssh").join("config"))
}

/// The host aliases `path` defines, in file order, each once. A missing or unreadable file has none.
pub fn hosts(path: &Path) -> Vec<String> {
	let home = crate::paths::home();
	hosts_with(path, home.as_deref())
}

/// [`hosts`] with an explicit home directory for `~`.
pub fn hosts_with(path: &Path, home: Option<&Path>) -> Vec<String> {
	let base = path.parent().map_or_else(|| PathBuf::from("."), Path::to_path_buf);
	let mut out = Vec::new();
	let mut seen = HashSet::new();
	let mut visited = HashSet::new();
	read(path, &base, home, 0, &mut out, &mut seen, &mut visited);
	out
}

fn read(
	path: &Path,
	base: &Path,
	home: Option<&Path>,
	depth: usize,
	out: &mut Vec<String>,
	seen: &mut HashSet<String>,
	visited: &mut HashSet<PathBuf>,
) {
	if depth > MAX_DEPTH {
		return;
	}
	let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
	// A file that includes itself, directly or round a loop, is read once.
	if !visited.insert(canonical) {
		return;
	}
	let Ok(text) = std::fs::read_to_string(path) else { return };
	for line in text.lines() {
		let (keyword, args) = split_line(line);
		match keyword.to_ascii_lowercase().as_str() {
			"host" => {
				for alias in args.into_iter().filter(|a| is_alias(a)) {
					if seen.insert(alias.clone()) {
						out.push(alias);
					}
				}
			}
			"include" => {
				for pattern in args {
					for file in expand(&pattern, base, home) {
						read(&file, base, home, depth + 1, out, seen, visited);
					}
				}
			}
			_ => {}
		}
	}
}

/// A line's keyword and arguments: `Host a b`, `Host=a`, `Host = "a b"`; comments and blank lines have no keyword.
fn split_line(line: &str) -> (String, Vec<String>) {
	let line = line.trim();
	if line.is_empty() || line.starts_with('#') {
		return (String::new(), Vec::new());
	}
	let end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
	let keyword = line[..end].to_owned();
	let rest = line[end..].trim_start_matches(|c: char| c.is_whitespace() || c == '=');
	(keyword, words(rest))
}

/// Splits arguments on whitespace, honouring double quotes, and drops a trailing comment.
fn words(s: &str) -> Vec<String> {
	let mut out = Vec::new();
	let mut cur = String::new();
	let mut quoted = false;
	let mut any = false;
	for c in s.chars() {
		match c {
			'"' => {
				quoted = !quoted;
				any = true;
			}
			'#' if !quoted && !any => break,
			c if c.is_whitespace() && !quoted => {
				if any || !cur.is_empty() {
					out.push(std::mem::take(&mut cur));
					any = false;
				}
			}
			c => {
				cur.push(c);
				any = true;
			}
		}
	}
	if any || !cur.is_empty() {
		out.push(cur);
	}
	out
}

/// A name that can be connected to: not a pattern and not a negation.
fn is_alias(s: &str) -> bool {
	!s.is_empty() && !s.contains(['*', '?', '!', '[', ']']) && !s.starts_with('-') && !s.chars().any(char::is_control)
}

/// The files an `Include` argument names: `~` expanded, relative paths taken from `base`, globs matched.
fn expand(pattern: &str, base: &Path, home: Option<&Path>) -> Vec<PathBuf> {
	let expanded = if let Some(rest) = pattern.strip_prefix("~/") {
		match home {
			Some(h) => h.join(rest),
			None => return Vec::new(),
		}
	} else if Path::new(pattern).is_absolute() {
		PathBuf::from(pattern)
	} else {
		base.join(pattern)
	};
	glob(&expanded)
}

/// Matches a path whose components may contain `*` and `?`, in sorted order. A path without wildcards is itself.
fn glob(path: &Path) -> Vec<PathBuf> {
	let mut current = vec![PathBuf::new()];
	for comp in path.components() {
		let name = comp.as_os_str().to_string_lossy().into_owned();
		let mut next = Vec::new();
		for dir in &current {
			if name.contains(['*', '?']) {
				let Ok(entries) = std::fs::read_dir(if dir.as_os_str().is_empty() { Path::new(".") } else { dir })
				else {
					continue;
				};
				let mut names: Vec<String> = entries
					.flatten()
					.map(|e| e.file_name().to_string_lossy().into_owned())
					.filter(|n| !n.starts_with('.') && wildcard(&name, n))
					.collect();
				names.sort();
				next.extend(names.into_iter().map(|n| dir.join(n)));
			} else {
				next.push(dir.join(comp.as_os_str()));
			}
		}
		current = next;
	}
	current.into_iter().filter(|p| p.is_file()).collect()
}

/// `*` and `?` matching of one file name.
fn wildcard(pattern: &str, name: &str) -> bool {
	let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
	fn go(p: &[char], n: &[char]) -> bool {
		match p.split_first() {
			None => n.is_empty(),
			Some(('*', rest)) => (0..=n.len()).any(|i| go(rest, &n[i..])),
			Some(('?', rest)) => !n.is_empty() && go(rest, &n[1..]),
			Some((c, rest)) => n.first() == Some(c) && go(rest, &n[1..]),
		}
	}
	go(&p, &n)
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::fs;

	/// A directory that goes away with the test.
	struct Dir(PathBuf);

	impl Dir {
		fn new(tag: &str) -> Self {
			let p = std::env::temp_dir().join(format!("tern-db-ssh-{}-{tag}", std::process::id()));
			let _ = fs::remove_dir_all(&p);
			fs::create_dir_all(&p).unwrap();
			Self(p)
		}

		fn file(&self, rel: &str, text: &str) -> PathBuf {
			let p = self.0.join(rel);
			fs::create_dir_all(p.parent().unwrap()).unwrap();
			fs::write(&p, text).unwrap();
			p
		}
	}

	impl Drop for Dir {
		fn drop(&mut self) {
			let _ = fs::remove_dir_all(&self.0);
		}
	}

	#[test]
	fn aliases_come_in_file_order_without_patterns_or_duplicates() {
		let d = Dir::new("plain");
		let cfg = d.file(
			"config",
			"# my hosts\nHost ds1.portainer\n  HostName 10.0.0.1\n  User root\n\nHost *\n  ServerAliveInterval 30\n\
			 host web db1  # two at once\nHost *.example.com !bad prod?\nHost=eq\nHost \"quoted\"\nHost ds1.portainer\n\
			 Match host foo\n  User x\nHostName=notahost\n",
		);
		assert_eq!(hosts_with(&cfg, None), ["ds1.portainer", "web", "db1", "eq", "quoted"]);
	}

	#[test]
	fn include_is_followed_with_globs_home_and_relative_paths() {
		let d = Dir::new("include");
		let cfg = d.file(
			"ssh/config",
			"Include conf.d/*.conf\nHost first\nInclude ~/extra/more\nInclude /nonexistent/x\nInclude missing\n",
		);
		d.file("ssh/conf.d/10-a.conf", "Host from-a\n");
		d.file("ssh/conf.d/20-b.conf", "Host from-b other-b\n");
		d.file("ssh/conf.d/skip.txt", "Host skipped\n");
		d.file("extra/more", "Host from-home\n");
		assert_eq!(hosts_with(&cfg, Some(&d.0)), ["from-a", "from-b", "other-b", "first", "from-home"]);
	}

	#[test]
	fn an_include_loop_ends_and_a_missing_file_has_no_hosts() {
		let d = Dir::new("loop");
		let a = d.file("a", "Host in-a\nInclude b\n");
		d.file("b", "Host in-b\nInclude a\n");
		assert_eq!(hosts_with(&a, None), ["in-a", "in-b"]);
		assert!(hosts_with(&d.0.join("nothing"), None).is_empty());
	}

	#[test]
	fn the_line_parser_reads_the_forms_ssh_accepts() {
		assert_eq!(split_line("  Host   a  b "), ("Host".into(), vec!["a".into(), "b".into()]));
		assert_eq!(split_line("Host=a"), ("Host".into(), vec!["a".into()]));
		assert_eq!(split_line("Host = \"a b\" c"), ("Host".into(), vec!["a b".into(), "c".into()]));
		assert_eq!(split_line("# Host a"), (String::new(), vec![]));
		assert_eq!(split_line("Host a # trailing"), ("Host".into(), vec!["a".into()]));
		assert!(wildcard("*.conf", "x.conf") && !wildcard("*.conf", "x.txt") && wildcard("a?c", "abc"));
	}
}
