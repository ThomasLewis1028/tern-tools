#![cfg(unix)]
//! Discovery, container lookup and the connection test against a throwaway sshd in front of local podman
//! containers. Ignored by default: they need the setup described in the README ("Development"), and they never touch
//! a real host.
//!
//! Environment:
//! - `TERN_DB6_SSH_STUB`: an ssh wrapper to the throwaway sshd whose remote PATH has a `docker` that is podman, except
//!   that the unpublished container's address is 127.0.0.1 (rootless podman's container addresses are not reachable
//!   from the host, so this is the stand-in for the address lookup).
//! - `TERN_DB6_SSH_PODMAN`: the same, with a remote PATH that has only `podman` (no `docker`).
//! - `TERN_DB6_PUB_PORT`: the host port a `postgres:17` container with `POSTGRES_DB=pubdb`, `POSTGRES_USER=pubuser`
//!   publishes. `TERN_DB6_STANDIN_PORT`: the port of a second one (`hiddendb`/`hiduser`) that stands in for the
//!   unpublished container `tdb6-hidden-db-1` (which has the same variables, on a user network).
//! - `TERN_DB_SSH` (the stub wrapper) and `PGPASSFILE` (a file with both passwords) for the connection tests.
//! - `TERN_DB6_SECRETS`: the passwords, comma-separated: none may appear in anything discovery transfers.

use tern_db::config::{Connection, Kind, SslMode};
use tern_db::discover::{self, Exec, Origin};
use tern_db::probe;

fn env(name: &str) -> String {
	std::env::var(name).unwrap_or_else(|_| panic!("set {name}: see the module docs"))
}

fn exec(wrapper: &str) -> Exec {
	Exec { ssh: Some("ds1.portainer".to_owned()), program: Some(env(wrapper)) }
}

fn assert_no_secrets(text: &str) {
	for secret in env("TERN_DB6_SECRETS").split(',') {
		assert!(!text.contains(secret), "a password reached the output of the host: {secret}");
	}
}

fn conn(name: &str, port: u16, database: &str, user: &str, container: Option<&str>) -> Connection {
	Connection {
		name: name.to_owned(),
		kind: Kind::Postgres,
		ssh: Some("ds1.portainer".to_owned()),
		host: "localhost".to_owned(),
		port,
		database: database.to_owned(),
		user: user.to_owned(),
		read_only: true,
		sslmode: SslMode::Prefer,
		container: container.map(str::to_owned),
		instance: None,
		auth: None,
		encrypt: None,
		trust_server_certificate: None,
		token_command: None,
		create: false,
		visibility: tern_db::config::Visibility::default(),
	}
}

#[test]
#[ignore = "needs the throwaway sshd and containers: see the module docs"]
fn discovery_over_ssh_lists_the_published_and_the_unpublished_container_without_a_password() {
	for wrapper in ["TERN_DB6_SSH_STUB", "TERN_DB6_SSH_PODMAN"] {
		let raw = exec(wrapper).run(&discover::discovery_script()).expect("the discovery script runs");
		assert_no_secrets(&raw);
		let d = discover::parse(&raw);
		assert!(d.errors.is_empty(), "{wrapper}: {:?}", d.errors);
		let find = |name: &str| {
			d.servers
				.iter()
				.find(|s| matches!(&s.origin, Origin::Container { name: n, .. } if n == name))
				.unwrap_or_else(|| panic!("{wrapper}: {name} not found in {:?}", d.servers))
		};
		let public = find("tdb6-pub");
		assert_eq!(public.where_(), format!("localhost:{}", env("TERN_DB6_PUB_PORT")));
		assert_eq!((public.db.as_deref(), public.user.as_deref()), (Some("pubdb"), Some("pubuser")));
		let hidden = find("tdb6-hidden-db-1");
		assert_eq!(hidden.where_(), "not published");
		assert_eq!((hidden.db.as_deref(), hidden.user.as_deref()), (Some("hiddendb"), Some("hiduser")));
		let p = hidden.prefill(Some("ds1.portainer"));
		assert_eq!(
			(p.name.as_str(), p.container.as_deref(), p.port),
			("tdb6-hidden (ds1)", Some("tdb6-hidden-db-1"), 5432)
		);
		assert_eq!(d.runtime.as_deref(), Some(if wrapper == "TERN_DB6_SSH_STUB" { "docker" } else { "podman" }));
		// Containers that are not PostgreSQL are not listed.
		assert!(!d.servers.iter().any(|s| s.title().contains("carmen")));
		println!(
			"{wrapper}: {} servers: {:?}",
			d.servers.len(),
			d.servers.iter().map(discover::Server::title).collect::<Vec<_>>()
		);
	}
}

#[test]
#[ignore = "needs the throwaway sshd and containers: see the module docs"]
fn the_address_of_an_unpublished_container_is_looked_up_with_the_real_engine() {
	let ip =
		discover::container_ip(&exec("TERN_DB6_SSH_PODMAN"), "tdb6-hidden-db-1").expect("podman reports an address");
	assert!(ip.is_ipv4() && !ip.is_loopback(), "{ip}");
	println!("tdb6-hidden-db-1 is at {ip}");
	let err = discover::container_ip(&exec("TERN_DB6_SSH_PODMAN"), "no-such-container").unwrap_err();
	assert!(
		err.contains("no-such-container") || err.to_lowercase().contains("no such"),
		"the engine's own words: {err}"
	);
}

#[test]
#[ignore = "needs the throwaway sshd and containers: see the module docs"]
fn the_connection_test_reaches_both_containers_through_ssh() {
	let mut steps = Vec::new();
	let published = conn("pub", env("TERN_DB6_PUB_PORT").parse().unwrap(), "pubdb", "pubuser", None);
	let (report, pw) =
		probe::test(&published, None, &mut |s| steps.push(s.to_owned())).expect("the published container");
	assert_eq!((report.user.as_str(), report.database.as_str()), ("pubuser", "pubdb"));
	assert!(report.version.starts_with("PostgreSQL 17"), "{}", report.version);
	assert!(
		report.databases.contains(&"pubdb".to_owned()) && !report.databases.iter().any(|d| d.starts_with("template"))
	);
	assert_eq!(pw.as_deref(), Some("pw-secret-6a"), "the password came from the pgpass file");
	assert!(steps.iter().any(|s| s.contains("ssh tunnel")), "{steps:?}");
	assert!(report.route.contains("ds1.portainer"), "{}", report.route);
	// The unpublished one: its address is looked up (the stand-in answers 127.0.0.1) and the tunnel goes there.
	let hidden =
		conn("hidden", env("TERN_DB6_STANDIN_PORT").parse().unwrap(), "hiddendb", "hiduser", Some("tdb6-hidden-db-1"));
	let mut steps = Vec::new();
	let (report, _) = probe::test(&hidden, None, &mut |s| steps.push(s.to_owned())).expect("the unpublished container");
	assert_eq!((report.user.as_str(), report.database.as_str()), ("hiduser", "hiddendb"));
	assert!(steps.first().is_some_and(|s| s.contains("address of container tdb6-hidden-db-1")), "{steps:?}");
	assert!(
		report.route.contains("127.0.0.1") && report.route.contains("container tdb6-hidden-db-1"),
		"{}",
		report.route
	);
	// A container that is not there says so.
	let missing = conn("missing", 5432, "d", "u", Some("no-such-container"));
	assert!(
		matches!(probe::test(&missing, None, &mut |_| {}), Err(probe::Failure::Other(m)) if m.contains("no-such-container") || m.to_lowercase().contains("no such"))
	);
}

#[test]
#[ignore = "runs the discovery script on this machine with whatever engine is installed (read-only)"]
fn discovery_on_this_machine_works_with_the_installed_engine() {
	let raw = Exec::new(None).run(&discover::discovery_script()).expect("the script runs locally");
	let d = discover::parse(&raw);
	assert!(d.errors.is_empty(), "{:?}", d.errors);
	// Only counts are printed: these are the machine's own containers.
	println!("runtime {:?}, {} servers, {} bytes of output", d.runtime, d.servers.len(), raw.len());
	for line in raw.lines() {
		assert!(
			["RT\t", "PS\t", "ENV\t", "SS\t", "ERR\t", "NORT"].iter().any(|p| line.starts_with(p)) || line.is_empty(),
			"every line is one of the records"
		);
	}
	assert!(!raw.to_uppercase().contains("PASSWORD"));
}
