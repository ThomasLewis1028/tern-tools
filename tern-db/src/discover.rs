//! Finding PostgreSQL servers on a host over ssh (or on this machine), without reading a secret.
//!
//! One read-only shell script runs on the host. It lists the running containers of Docker (else Podman) that look
//! like PostgreSQL and the `postgres` processes listening on the host itself. For each container it asks the engine
//! for a few facts with a `--format` template, and the template is where the safety is: it reads `.Config.Env` only
//! to test a key's name and to print the value of `POSTGRES_DB` and `POSTGRES_USER`, nothing else (DEC-024). The
//! password never leaves the host, so it cannot be transferred, logged or shown; the parser here refuses anything
//! but the records the script prints.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::config::is_container_name;
use crate::tunnel::ssh_program;

/// How long a command on the host may take.
pub const EXEC_TIMEOUT: Duration = Duration::from_secs(25);

/// Where commands run: over ssh as an alias, or here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exec {
	/// The ssh alias, or `None` for this machine.
	pub ssh: Option<String>,
	/// The ssh program, when it is not `$TERN_DB_SSH` or `ssh` (tests that need two hosts in one process).
	pub program: Option<String>,
}

/// A command that did not give output.
#[derive(Debug, thiserror::Error)]
pub enum ExecError {
	/// The program could not start.
	#[error("cannot run `{program}`: {source}")]
	Spawn {
		/// The program.
		program: String,
		/// Why.
		source: std::io::Error,
	},
	/// It did not finish in time.
	#[error("timed out after {} s{}", EXEC_TIMEOUT.as_secs(), hint(stderr))]
	Timeout {
		/// What it printed on stderr.
		stderr: String,
	},
	/// It failed.
	#[error("{}", failure(status, stderr))]
	Failed {
		/// The exit status.
		status: String,
		/// What it printed on stderr, verbatim.
		stderr: String,
	},
}

fn hint(stderr: &str) -> String {
	let s = stderr.trim();
	if s.is_empty() { String::new() } else { format!(":\n{s}") }
}

fn failure(status: &str, stderr: &str) -> String {
	let s = stderr.trim();
	if s.is_empty() { format!("the command failed ({status})") } else { s.to_owned() }
}

/// One argument quoted for a POSIX shell.
pub fn quote(s: &str) -> String {
	format!("'{}'", s.replace('\'', "'\\''"))
}

impl Exec {
	/// Commands on `ssh`'s host, or on this machine for `None`.
	pub const fn new(ssh: Option<String>) -> Self {
		Self { ssh, program: None }
	}

	/// Runs `script` with `sh -c` on the host and returns its standard output.
	pub fn run(&self, script: &str) -> Result<String, ExecError> {
		let mut cmd;
		let program;
		match &self.ssh {
			Some(alias) => {
				program = self.program.clone().unwrap_or_else(ssh_program);
				cmd = Command::new(&program);
				cmd.args([
					"-o",
					"BatchMode=yes",
					"-o",
					"ConnectTimeout=8",
					"-o",
					"ControlMaster=no",
					"-o",
					"ControlPath=none",
				])
				.arg("--")
				.arg(alias)
				.arg(format!("sh -c {}", quote(script)));
			}
			None if cfg!(windows) => {
				return Err(ExecError::Failed {
					status: "unsupported".to_owned(),
					stderr: "Looking on this machine needs a POSIX shell (sh), which Windows does not have. Pick an ssh host \
					         in Where, or type the server in by hand."
						.to_owned(),
				});
			}
			None => {
				program = "sh".to_owned();
				cmd = Command::new("sh");
				cmd.args(["-c", script]);
			}
		}
		cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
		let mut child = cmd.spawn().map_err(|source| ExecError::Spawn { program: program.clone(), source })?;
		let drain = |pipe: Option<Box<dyn Read + Send>>| {
			std::thread::spawn(move || {
				let mut buf = Vec::new();
				if let Some(mut p) = pipe {
					let _ = p.read_to_end(&mut buf);
				}
				String::from_utf8_lossy(&buf).into_owned()
			})
		};
		let out = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
		let err = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
		let deadline = Instant::now() + EXEC_TIMEOUT;
		let status = loop {
			match child.try_wait() {
				Ok(Some(s)) => break Some(s),
				Ok(None) if Instant::now() >= deadline => {
					let _ = child.kill();
					let _ = child.wait();
					break None;
				}
				Ok(None) => std::thread::sleep(Duration::from_millis(20)),
				Err(source) => return Err(ExecError::Spawn { program, source }),
			}
		};
		let (stdout, stderr) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
		match status {
			None => Err(ExecError::Timeout { stderr }),
			Some(s) if s.success() => Ok(stdout),
			Some(s) => Err(ExecError::Failed { status: s.to_string(), stderr }),
		}
	}
}

/// The words of a container image that make it a PostgreSQL server.
const IMAGE_WORDS: [&str; 3] = ["postgres", "postgis", "timescale"];

/// The Go template that prints one `ENV` record for a container. It prints facts, never the environment:
/// the values of `POSTGRES_DB` and `POSTGRES_USER`, and `pg;` when a `POSTGRES_` key (or the image's `PGDATA`)
/// exists. `POSTGRES_PASSWORD` is not named and no template action prints a value but those two.
const ENV_TEMPLATE: &str = concat!(
	r#"ENV{{"\t"}}{{.Id}}{{"\t"}}{{.Config.Image}}{{"\t"}}"#,
	r#"{{range .Config.Env}}{{$kv := split . "="}}{{$k := index $kv 0}}"#,
	r#"{{if eq $k "POSTGRES_DB"}}db={{index $kv 1}};{{end}}"#,
	r#"{{if eq $k "POSTGRES_USER"}}user={{index $kv 1}};{{end}}"#,
	r#"{{if gt (len $k) 8}}{{if eq (slice $k 0 9) "POSTGRES_"}}pg;{{end}}{{end}}"#,
	r#"{{if eq $k "PGDATA"}}pg;{{end}}"#,
	r#"{{end}}{{"\t"}}"#,
	r#"{{range $p, $_ := .Config.ExposedPorts}}{{$p}} {{end}}"#,
);

/// The template for one `PS` record.
const PS_TEMPLATE: &str = r#"PS{{"\t"}}{{.ID}}{{"\t"}}{{.Names}}{{"\t"}}{{.Image}}{{"\t"}}{{.Ports}}"#;

/// The script that lists what is there. Its output is the records [`parse`] reads. It tries Docker, then Podman, and
/// stops at the first engine that answers; an engine that does not (no permission, no daemon) is reported verbatim
/// and the next is tried.
pub fn discovery_script() -> String {
	format!(
		r#"tried=0
for rt in docker podman; do
  command -v "$rt" >/dev/null 2>&1 || continue
  tried=1
  if out=$("$rt" ps --no-trunc --format {ps} 2>&1); then
    printf 'RT\t%s\n' "$rt"
    printf '%s\n' "$out"
    ids=$("$rt" ps -q --no-trunc 2>/dev/null)
    if [ -n "$ids" ]; then
      # shellcheck disable=SC2086
      "$rt" inspect --format {env} $ids 2>&1 | while IFS= read -r l; do printf '%s\n' "$l"; done
    fi
    break
  else
    printf '%s\n' "$out" | while IFS= read -r l; do printf 'ERR\t%s: %s\n' "$rt" "$l"; done
  fi
done
if [ "$tried" = 0 ]; then printf 'NORT\n'; fi
if command -v ss >/dev/null 2>&1; then
  ss -ltnp 2>/dev/null | grep -i postgres | while IFS= read -r l; do printf 'SS\t%s\n' "$l"; done
fi
true
"#,
		ps = quote(PS_TEMPLATE),
		env = quote(ENV_TEMPLATE),
	)
}

/// The script that prints the container's addresses on its networks, one per line, for [`parse_container_ip`].
/// `None` when `name` is not a container name (it is put in a command line).
pub fn container_ip_script(name: &str) -> Option<String> {
	if !is_container_name(name) {
		return None;
	}
	Some(format!(
		r#"rt=
for c in docker podman; do
  if command -v "$c" >/dev/null 2>&1; then rt=$c; break; fi
done
if [ -z "$rt" ]; then echo "neither docker nor podman is installed" >&2; exit 127; fi
exec "$rt" inspect --format {tpl} -- {name}
"#,
		tpl = quote(r#"{{range .NetworkSettings.Networks}}{{.IPAddress}}{{"\n"}}{{end}}"#),
		name = quote(name),
	))
}

/// The first address in a [`container_ip_script`] answer.
pub fn parse_container_ip(output: &str) -> Option<std::net::IpAddr> {
	output.lines().find_map(|l| l.trim().parse::<std::net::IpAddr>().ok())
}

/// Resolves the address of `container` on `exec`'s host, now (it changes when the container is recreated).
pub fn container_ip(exec: &Exec, container: &str) -> Result<std::net::IpAddr, String> {
	let script = container_ip_script(container).ok_or_else(|| format!("{container:?} is not a container name"))?;
	let out = exec.run(&script).map_err(|e| e.to_string())?;
	parse_container_ip(&out).ok_or_else(|| {
		format!("container {container} has no address on a network (is it running, and not on the host network?)")
	})
}

/// What a PostgreSQL server found on the host is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
	/// A container.
	Container {
		/// Its name.
		name: String,
		/// Its image as named at creation (`postgres:17`), or what `ps` shows.
		image: String,
	},
	/// A `postgres` process listening on the host.
	Host,
}

/// Where a published container port is on the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
	/// The address it is bound to, as `localhost` or an address.
	pub host: String,
	/// The port on the host.
	pub port: u16,
}

/// A PostgreSQL server found by [`parse`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
	/// What it is.
	pub origin: Origin,
	/// The port on the host, when it has one. A container with none is reached on its network (`container`).
	pub published: Option<Published>,
	/// The port the server listens on inside its container (5432 unless the image exposes another).
	pub container_port: u16,
	/// `POSTGRES_DB`, when set.
	pub db: Option<String>,
	/// `POSTGRES_USER`, when set.
	pub user: Option<String>,
}

/// What [`parse`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Discovery {
	/// `docker` or `podman`, when one is installed.
	pub runtime: Option<String>,
	/// Neither is.
	pub no_runtime: bool,
	/// What the engine printed on stderr, verbatim ("permission denied…").
	pub errors: Vec<String>,
	/// The servers, containers first.
	pub servers: Vec<Server>,
}

/// The fields a form fills from a [`Server`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefill {
	/// A suggested connection name.
	pub name: String,
	/// The host as the ssh host sees it.
	pub host: String,
	/// The port.
	pub port: u16,
	/// The database.
	pub database: String,
	/// The role.
	pub user: String,
	/// The container to look up at connect time, for a server with no published port.
	pub container: Option<String>,
}

impl Server {
	/// A line for the list: what and where.
	pub fn title(&self) -> String {
		match &self.origin {
			Origin::Container { name, .. } => name.clone(),
			Origin::Host => "postgres on the host".to_owned(),
		}
	}

	/// The image, or "process".
	pub fn image(&self) -> String {
		match &self.origin {
			Origin::Container { image, .. } => image.clone(),
			Origin::Host => "process".to_owned(),
		}
	}

	/// The published port, or "not published".
	pub fn where_(&self) -> String {
		match &self.published {
			Some(p) => format!("{}:{}", p.host, p.port),
			None => "not published".to_owned(),
		}
	}

	/// The form's defaults for this server, found through `alias` (an ssh alias; `None` is this machine).
	pub fn prefill(&self, alias: Option<&str>) -> Prefill {
		let user = self.user.clone().unwrap_or_else(|| "postgres".to_owned());
		let database = self.db.clone().or_else(|| self.user.clone()).unwrap_or_else(|| "postgres".to_owned());
		let base = match &self.origin {
			Origin::Container { name, .. } => base_name(name),
			Origin::Host => "postgres".to_owned(),
		};
		let name = connection_name(&base, alias);
		match (&self.origin, &self.published) {
			(_, Some(p)) => Prefill { name, host: p.host.clone(), port: p.port, database, user, container: None },
			(Origin::Container { name: c, .. }, None) => Prefill {
				name,
				host: "localhost".to_owned(),
				port: self.container_port,
				database,
				user,
				container: Some(c.clone()),
			},
			(Origin::Host, None) => {
				Prefill { name, host: "localhost".to_owned(), port: 5432, database, user, container: None }
			}
		}
	}
}

/// The words a container name loses: what the compose file called the service, not what it holds.
const SUFFIXES: [&str; 8] = ["-postgresql", "-postgres", "-database", "-db", "-pg", "_postgres", "_db", "_pg"];

/// `quartermaster-postgres-1` → `quartermaster`; `nextcloud-nextcloud-db-1` → `nextcloud`;
/// `recipes-db_recipes-1` → `recipes`.
pub fn base_name(container: &str) -> String {
	let mut s = container.trim().to_owned();
	// The replica number.
	if let Some((head, tail)) = s.rsplit_once(['-', '_'])
		&& !tail.is_empty()
		&& tail.chars().all(|c| c.is_ascii_digit())
		&& !head.is_empty()
	{
		s = head.to_owned();
	}
	// `project-db_project`: the service name repeats the project.
	for marker in ["-db_", "-postgres_", "-pg_"] {
		if let Some(at) = s.to_lowercase().find(marker)
			&& at > 0
		{
			s.truncate(at);
		}
	}
	loop {
		let lower = s.to_lowercase();
		let Some(suffix) = SUFFIXES.iter().find(|x| lower.ends_with(**x) && lower.len() > x.len()) else { break };
		s.truncate(s.len() - suffix.len());
	}
	// `nextcloud-nextcloud`: the project and the service share a name.
	let tokens: Vec<&str> = s.split('-').collect();
	if tokens.len() >= 2 && tokens.len().is_multiple_of(2) {
		let (a, b) = tokens.split_at(tokens.len() / 2);
		if a == b {
			s = a.join("-");
		}
	}
	if s.is_empty() { container.to_owned() } else { s }
}

/// `quartermaster (ds1)`: the base name and the place, which is the ssh alias up to its first dot (`ds1.portainer` is
/// `ds1`), or `local`.
pub fn connection_name(base: &str, alias: Option<&str>) -> String {
	let place = alias.map_or("local", |a| a.split('.').next().filter(|s| !s.is_empty()).unwrap_or(a));
	format!("{base} ({place})")
}

/// `name`, or `name 2`, `name 3`… when `taken` has it.
pub fn unique_name(name: &str, taken: &[String]) -> String {
	if !taken.iter().any(|t| t == name) {
		return name.to_owned();
	}
	(2..).map(|n| format!("{name} {n}")).find(|n| !taken.contains(n)).unwrap_or_else(|| name.to_owned())
}

/// One container's facts, collected from its `PS` and `ENV` records.
#[derive(Default)]
struct Raw {
	id: String,
	name: String,
	ps_image: String,
	ports: String,
	cfg_image: Option<String>,
	db: Option<String>,
	user: Option<String>,
	pg_key: bool,
	exposed: Vec<u16>,
	has_ps: bool,
}

/// Reads the records the discovery script prints. Anything else is ignored, and so is any line that mentions a
/// password, whatever it is (a belt on top of the remote filter).
pub fn parse(output: &str) -> Discovery {
	let mut d = Discovery::default();
	let mut raws: Vec<Raw> = Vec::new();
	let mut listeners: Vec<u16> = Vec::new();
	for line in output.lines() {
		if line.to_ascii_uppercase().contains("PASSWORD") {
			continue;
		}
		let mut f = line.split('\t');
		match f.next().unwrap_or_default() {
			"RT" => d.runtime = f.next().map(str::to_owned).filter(|s| !s.is_empty()),
			"NORT" => d.no_runtime = true,
			"ERR" => {
				let text = f.collect::<Vec<_>>().join("\t");
				if !text.trim().is_empty() {
					d.errors.push(text);
				}
			}
			"PS" => {
				let (id, name, image, ports) = (f.next(), f.next(), f.next(), f.next());
				let (Some(id), Some(name)) = (id, name) else { continue };
				let raw = entry(&mut raws, id);
				raw.has_ps = true;
				// Docker lists a container's names comma-separated; the first is its own.
				raw.name = name.split(',').next().unwrap_or(name).trim().trim_start_matches('/').to_owned();
				raw.ps_image = image.unwrap_or_default().to_owned();
				raw.ports = ports.unwrap_or_default().to_owned();
			}
			"ENV" => {
				let (id, image, flags, exposed) = (f.next(), f.next(), f.next(), f.next());
				let Some(id) = id else { continue };
				let raw = entry(&mut raws, id);
				raw.cfg_image = image.map(str::to_owned).filter(|s| !s.is_empty());
				for part in flags.unwrap_or_default().split(';') {
					if let Some(v) = part.strip_prefix("db=") {
						raw.db = Some(v.to_owned()).filter(|v| !v.is_empty());
					} else if let Some(v) = part.strip_prefix("user=") {
						raw.user = Some(v.to_owned()).filter(|v| !v.is_empty());
					} else if part == "pg" {
						raw.pg_key = true;
					}
				}
				raw.exposed = exposed
					.unwrap_or_default()
					.split_whitespace()
					.filter_map(|p| p.split('/').next()?.parse().ok())
					.collect();
			}
			"SS" => {
				if let Some(port) = listener_port(&f.collect::<Vec<_>>().join("\t"))
					&& !listeners.contains(&port)
				{
					listeners.push(port);
				}
			}
			_ => {}
		}
	}
	for raw in raws.into_iter().filter(|r| r.has_ps) {
		let image = raw.cfg_image.clone().unwrap_or_else(|| raw.ps_image.clone());
		let published = published_port(&raw.ports, 5432)
			.or_else(|| raw.exposed.first().and_then(|p| published_port(&raw.ports, *p)));
		let exposes_5432 = raw.exposed.contains(&5432) || raw.ports.contains("5432/") || raw.ports.contains("->5432");
		if !(is_postgres_image(&image) || is_postgres_image(&raw.ps_image) || raw.pg_key || exposes_5432) {
			continue;
		}
		let container_port = if raw.exposed.contains(&5432) || raw.exposed.is_empty() { 5432 } else { raw.exposed[0] };
		d.servers.push(Server {
			origin: Origin::Container { name: raw.name, image },
			published: published.map(|(host, port)| Published { host, port }),
			container_port,
			db: raw.db,
			user: raw.user,
		});
	}
	for port in listeners {
		d.servers.push(Server {
			origin: Origin::Host,
			published: Some(Published { host: "localhost".to_owned(), port }),
			container_port: 5432,
			db: None,
			user: None,
		});
	}
	d
}

/// The record for `id`, matched by prefix either way (`ps` may show a short id).
fn entry<'a>(raws: &'a mut Vec<Raw>, id: &str) -> &'a mut Raw {
	let at =
		raws.iter().position(|r| !r.id.is_empty() && !id.is_empty() && (r.id.starts_with(id) || id.starts_with(&r.id)));
	match at {
		Some(i) => {
			if id.len() > raws[i].id.len() {
				raws[i].id = id.to_owned();
			}
			&mut raws[i]
		}
		None => {
			raws.push(Raw { id: id.to_owned(), ..Raw::default() });
			raws.last_mut().expect("just pushed")
		}
	}
}

/// Whether an image reference names PostgreSQL: its repository, without registry, tag or digest, has one of the words.
pub fn is_postgres_image(image: &str) -> bool {
	let repo = image.split('@').next().unwrap_or(image);
	let repo = repo.rsplit_once(':').filter(|(_, tag)| !tag.contains('/')).map_or(repo, |(r, _)| r).to_lowercase();
	IMAGE_WORDS.iter().any(|w| repo.contains(w))
}

/// The host port a container port is published on, from `ps`'s `127.0.0.1:5105->5432/tcp, [::]:5105->5432/tcp`.
/// The host is `localhost` for a wildcard or loopback address.
fn published_port(ports: &str, container_port: u16) -> Option<(String, u16)> {
	for entry in ports.split(',') {
		let entry = entry.trim();
		let Some((left, right)) = entry.split_once("->") else { continue };
		let cport: u16 = right.split('/').next()?.parse().ok()?;
		if cport != container_port || right.contains("/udp") {
			continue;
		}
		let (host, port) = left.rsplit_once(':')?;
		let port: u16 = port.parse().ok()?;
		let host = host.trim_matches(['[', ']']);
		let host = if matches!(host, "" | "0.0.0.0" | "::" | "*" | "127.0.0.1" | "::1") { "localhost" } else { host };
		return Some((host.to_owned(), port));
	}
	None
}

/// The port of an `ss -ltnp` line that has a `postgres` process: `LISTEN 0 244 127.0.0.1:5432 0.0.0.0:* users:(("postgres",…))`.
fn listener_port(line: &str) -> Option<u16> {
	if !line.contains("\"postgres\"") && !line.to_lowercase().contains("postgres") {
		return None;
	}
	let cols: Vec<&str> = line.split_whitespace().collect();
	let local = cols.get(3)?;
	local.rsplit_once(':')?.1.parse().ok()
}

#[cfg(test)]
mod tests {
	use super::*;

	/// What the script prints on a host like ds1.portainer, as `docker` formats it.
	const DOCKER: &str = "RT\tdocker\n\
PS\t1111aaaa\tklods-postgres-1\tpostgres:17\t127.0.0.1:5105->5432/tcp\n\
PS\t2222bbbb\tquartermaster-postgres-1\tsha256:4f9a1c\t127.0.0.1:5115->5432/tcp\n\
PS\t3333cccc\twiki-js-db-1\tpostgres:18\t5432/tcp\n\
PS\t4444dddd\tnextcloud-nextcloud-db-1\tpostgres:16\t5432/tcp\n\
PS\t5555eeee\trecipes-db_recipes-1\tpostgres:16-alpine\t5432/tcp\n\
PS\t6666ffff\tnginx\tnginx:latest\t0.0.0.0:80->80/tcp, [::]:80->80/tcp\n\
PS\t7777aaaa\tpgbouncer\tedoburu/pgbouncer\t0.0.0.0:6432->5432/tcp, :::6432->5432/tcp\n\
ENV\t1111aaaa\tpostgres:17\tdb=klods;user=klods;pg;\t5432/tcp \n\
ENV\t2222bbbb\tquartermaster-db:latest\tdb=quartermaster;user=qm;pg;\t5432/tcp \n\
ENV\t3333cccc\tpostgres:18\tpg;\t5432/tcp \n\
ENV\t4444dddd\tpostgres:16\tuser=nextcloud;pg;\t5432/tcp \n\
ENV\t5555eeee\tpostgres:16-alpine\tdb=recipes;pg;\t5432/tcp \n\
ENV\t6666ffff\tnginx:latest\t\t80/tcp \n\
ENV\t7777aaaa\tedoburu/pgbouncer\t\t5432/tcp \n\
SS\tLISTEN 0 244 127.0.0.1:5432 0.0.0.0:* users:((\"postgres\",pid=812,fd=6))\n\
SS\tLISTEN 0 244 [::1]:5432 [::]:* users:((\"postgres\",pid=812,fd=7))\n";

	fn names(d: &Discovery) -> Vec<String> {
		d.servers.iter().map(Server::title).collect()
	}

	#[test]
	fn docker_output_lists_published_and_unpublished_servers() {
		let d = parse(DOCKER);
		assert_eq!(d.runtime.as_deref(), Some("docker"));
		assert_eq!(
			names(&d),
			[
				"klods-postgres-1",
				"quartermaster-postgres-1",
				"wiki-js-db-1",
				"nextcloud-nextcloud-db-1",
				"recipes-db_recipes-1",
				"pgbouncer",
				"postgres on the host"
			]
		);
		let by = |n: &str| d.servers.iter().find(|s| s.title() == n).unwrap();
		assert_eq!(by("klods-postgres-1").where_(), "localhost:5105");
		assert_eq!(by("quartermaster-postgres-1").where_(), "localhost:5115");
		assert_eq!(
			by("quartermaster-postgres-1").image(),
			"quartermaster-db:latest",
			"the configured image beats a hash"
		);
		assert_eq!(by("wiki-js-db-1").where_(), "not published");
		assert_eq!(by("pgbouncer").where_(), "localhost:6432", "it exposes 5432, so it is listed");
		assert_eq!(by("postgres on the host").where_(), "localhost:5432");
		assert_eq!(
			d.servers.iter().filter(|s| s.origin == Origin::Host).count(),
			1,
			"v4 and v6 listeners are one server"
		);
		assert!(!names(&d).contains(&"nginx".to_owned()));
	}

	#[test]
	fn podman_output_reads_the_same() {
		let d = parse(
			"RT\tpodman\nPS\tabcdef0123456789\tpg-test\tdocker.io/library/postgres:17\t127.0.0.1:40123->5432/tcp\n\
PS\t0123456789abcdef\tpg-hidden\tlocalhost/custom:1\t\n\
ENV\tabcdef0123456789abcdef0123456789\tdocker.io/library/postgres:17\tdb=app;user=app;pg;\t5432/tcp \n\
ENV\t0123456789abcdef0123456789abcdef\tlocalhost/custom:1\tdb=hidden;user=hu;pg;\t \n",
		);
		assert_eq!(d.runtime.as_deref(), Some("podman"));
		assert_eq!(d.servers.len(), 2);
		assert_eq!(d.servers[0].published, Some(Published { host: "localhost".into(), port: 40123 }));
		assert_eq!((d.servers[0].db.as_deref(), d.servers[0].user.as_deref()), (Some("app"), Some("app")));
		// No Postgres image and no 5432 anywhere, but a POSTGRES_ key: still found, with 5432 assumed.
		assert_eq!(
			(d.servers[1].title().as_str(), d.servers[1].where_().as_str(), d.servers[1].container_port),
			("pg-hidden", "not published", 5432)
		);
	}

	#[test]
	fn engine_errors_and_a_missing_engine_pass_through() {
		let d =
			parse("RT\tdocker\nERR\tpermission denied while trying to connect to the Docker daemon socket\nERR\t\n");
		assert_eq!(d.errors, ["permission denied while trying to connect to the Docker daemon socket"]);
		assert!(d.servers.is_empty());
		assert!(parse("NORT\n").no_runtime);
		assert!(parse("").servers.is_empty() && parse("garbage\n\u{0}\n").servers.is_empty());
	}

	#[test]
	fn a_password_cannot_get_through_the_parser() {
		// A host (or a bug) that printed the environment anyway: nothing of it reaches a field or a message.
		let hostile = "RT\tdocker\nPS\t1111aaaa\tdb-1\tpostgres:17\t127.0.0.1:5105->5432/tcp\n\
ENV\t1111aaaa\tpostgres:17\tdb=app;user=app;POSTGRES_PASSWORD=hunter2;pg;\t5432/tcp \n\
ENV\t1111aaaa\tpostgres:17\tpassword=hunter2\t5432/tcp\n\
ERR\tPOSTGRES_PASSWORD=hunter2\n\
PS\t2222bbbb\tdb-2\tpostgres:17\t5432/tcp POSTGRES_PASSWORD=hunter2\n\
SS\tLISTEN 0 1 127.0.0.1:5432 x users:((\"postgres\")) POSTGRES_PASSWORD=hunter2\n\
PGPASSWORD=hunter2\n";
		let d = parse(hostile);
		let shown = format!("{d:?} {:?}", d.servers.iter().map(Server::title).collect::<Vec<_>>());
		assert!(!shown.contains("hunter2"), "{shown}");
		assert!(d.errors.is_empty());
		// The unpolluted records of the same containers still parse.
		let ok = parse(
			"PS\t1111aaaa\tdb-1\tpostgres:17\t127.0.0.1:5105->5432/tcp\nENV\t1111aaaa\tpostgres:17\tdb=app;user=app;pg;\t5432/tcp \n",
		);
		assert_eq!(ok.servers[0].db.as_deref(), Some("app"));
	}

	#[test]
	fn the_remote_command_only_ever_prints_the_two_values_it_is_allowed_to() {
		let script = discovery_script();
		// The template reads the environment only to test key names and print the two values.
		assert_eq!(script.matches(".Config.Env").count(), 1, "one use of the environment");
		let range = r#"{{range .Config.Env}}{{$kv := split . "="}}{{$k := index $kv 0}}"#;
		assert!(script.contains(range), "every entry is split before anything is printed");
		let prints: Vec<&str> = script.split("{{index $kv 1}}").collect();
		assert_eq!(prints.len(), 3, "exactly two places print a value");
		assert!(
			prints[0].ends_with(r#"{{if eq $k "POSTGRES_DB"}}db="#)
				&& prints[1].ends_with(r#"{{if eq $k "POSTGRES_USER"}}user="#),
			"{prints:?}"
		);
		// Nothing dumps the environment or the whole container.
		for banned in [
			"PASSWORD",
			"printenv",
			"env |",
			"json",
			"{{.Config}}",
			"{{.Config.Env}}",
			"{{.}}",
			"docker exec",
			"exec \"$rt\" exec",
			" logs",
			"cat /",
		] {
			assert!(!script.contains(banned), "the script must not contain {banned:?}");
		}
		assert!(script.contains("inspect --format"), "inspect is always given a template");
		assert!(!script.contains("inspect $ids") && !script.contains("inspect \"$ids\""));
		// It is read-only: no engine verb that changes anything.
		for verb in [" rm ", " run ", " stop ", " start ", " restart ", " kill ", " exec ", " cp "] {
			assert!(!script.contains(verb), "{verb:?}");
		}
	}

	#[test]
	fn the_container_address_command_quotes_its_name() {
		let s = container_ip_script("wiki-js-db-1").unwrap();
		assert!(s.contains("inspect --format") && s.contains("-- 'wiki-js-db-1'"), "{s}");
		for bad in ["a b", "a;b", "$(id)", "-x", "", "a'b", "a\nb"] {
			assert!(container_ip_script(bad).is_none(), "{bad:?}");
		}
		assert_eq!(parse_container_ip("\n172.18.0.4\n"), Some("172.18.0.4".parse().unwrap()));
		assert_eq!(
			parse_container_ip("172.18.0.4\n10.1.0.2\n"),
			Some("172.18.0.4".parse().unwrap()),
			"the first network"
		);
		assert_eq!(parse_container_ip("\n\n"), None);
		assert_eq!(parse_container_ip("<no value>"), None);
	}

	#[test]
	fn names_are_derived_from_the_container_and_the_alias() {
		for (container, base) in [
			("klods-postgres-1", "klods"),
			("quartermaster-postgres-1", "quartermaster"),
			("wiki-js-db-1", "wiki-js"),
			("nextcloud-nextcloud-db-1", "nextcloud"),
			("recipes-db_recipes-1", "recipes"),
			("postgres", "postgres"),
			("db", "db"),
			("my_app_pg", "my_app"),
			("pg-main", "pg-main"),
			("shop-postgres-db-2", "shop"),
		] {
			assert_eq!(base_name(container), base, "{container}");
		}
		assert_eq!(connection_name("quartermaster", Some("ds1.portainer")), "quartermaster (ds1)");
		assert_eq!(connection_name("x", Some("ds1")), "x (ds1)");
		assert_eq!(connection_name("x", None), "x (local)");
		let taken = vec!["x (ds1)".to_owned(), "x (ds1) 2".to_owned()];
		assert_eq!(unique_name("x (ds1)", &taken), "x (ds1) 3");
		assert_eq!(unique_name("y (ds1)", &taken), "y (ds1)");
	}

	#[test]
	fn picking_a_server_fills_the_form() {
		let d = parse(DOCKER);
		let by = |n: &str| d.servers.iter().find(|s| s.title() == n).unwrap();
		let q = by("quartermaster-postgres-1").prefill(Some("ds1.portainer"));
		assert_eq!(
			q,
			Prefill {
				name: "quartermaster (ds1)".into(),
				host: "localhost".into(),
				port: 5115,
				database: "quartermaster".into(),
				user: "qm".into(),
				container: None
			}
		);
		// No POSTGRES_DB: the database is the user; no user either: postgres.
		let n = by("nextcloud-nextcloud-db-1").prefill(Some("ds1.portainer"));
		assert_eq!(
			(n.database.as_str(), n.user.as_str(), n.container.as_deref(), n.port),
			("nextcloud", "nextcloud", Some("nextcloud-nextcloud-db-1"), 5432)
		);
		let w = by("wiki-js-db-1").prefill(Some("ds1.portainer"));
		assert_eq!((w.database.as_str(), w.user.as_str(), w.name.as_str()), ("postgres", "postgres", "wiki-js (ds1)"));
		let h = by("postgres on the host").prefill(None);
		assert_eq!((h.name.as_str(), h.port, h.container), ("postgres (local)", 5432, None));
	}

	#[test]
	fn image_names_are_matched_without_registry_tag_or_digest() {
		for yes in [
			"postgres:17",
			"docker.io/library/postgres",
			"postgis/postgis:16-3.4",
			"timescale/timescaledb:latest-pg16",
			"registry:5000/team/postgres@sha256:abc",
			"bitnami/postgresql:16",
		] {
			assert!(is_postgres_image(yes), "{yes}");
		}
		for no in ["nginx:latest", "sha256:4f9a1c", "dpage/pgadmin4", "redis:7"] {
			assert!(!is_postgres_image(no), "{no}");
		}
	}

	#[test]
	fn quoting_survives_a_single_quote() {
		assert_eq!(quote("it's"), "'it'\\''s'");
		assert_eq!(quote("plain"), "'plain'");
	}
}
