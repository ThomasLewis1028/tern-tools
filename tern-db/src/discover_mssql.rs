//! Finding SQL Server for the add form (DEC-038): Azure SQL servers and databases through the Azure CLI when it is
//! installed and logged in (read-only: `az account show`, `az sql server list`, `az sql db list`), and the instances a
//! host announces through SQL Browser (UDP 1434).

use std::net::{ToSocketAddrs, UdpSocket};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;

use crate::config::Auth;

/// What the form fills from one found server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefill {
	/// A suggested connection name.
	pub name: String,
	/// The host.
	pub host: String,
	/// The port.
	pub port: u16,
	/// The named instance, for one found through SQL Browser.
	pub instance: Option<String>,
	/// The database, empty for the login's default.
	pub database: String,
	/// How to log in.
	pub auth: Auth,
}

/// One row of the found list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
	/// `shop.database.windows.net` or `SQLEXPRESS`.
	pub title: String,
	/// What it is, for the second line.
	pub detail: String,
	pub prefill: Prefill,
}

/// What a search found, and what it could not ask.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Discovery {
	pub found: Vec<Found>,
	/// Why a source gave nothing ("az is not installed", "no answer from SQL Browser…").
	pub notes: Vec<String>,
}

/// The Azure CLI's name on this machine.
const AZ: &str = if cfg!(windows) { "az.cmd" } else { "az" };

/// Searches both sources. `host` is the one to ask SQL Browser (`None` when the connection goes through ssh, which
/// cannot carry UDP).
pub fn search(host: Option<&str>) -> Discovery {
	let mut d = Discovery::default();
	match azure() {
		Ok(found) => d.found.extend(found),
		Err(note) => d.notes.push(note),
	}
	match host {
		Some(h) if !h.is_empty() => match browser(h) {
			Ok(found) => d.found.extend(found),
			Err(note) => d.notes.push(note),
		},
		_ => d.notes.push("SQL Browser is asked for a host reached directly (not through ssh)".to_owned()),
	}
	d
}

fn az(args: &[&str]) -> Result<String, String> {
	let out = Command::new(AZ).args(args).stdin(Stdio::null()).output().map_err(|e| {
		if e.kind() == std::io::ErrorKind::NotFound {
			"az is not installed: Azure SQL servers are not listed".to_owned()
		} else {
			format!("could not run az: {e}")
		}
	})?;
	if !out.status.success() {
		let err = String::from_utf8_lossy(&out.stderr);
		return Err(format!("az {} failed: {}", args.first().copied().unwrap_or(""), first_line(&err)));
	}
	Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn first_line(text: &str) -> String {
	text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("no output").to_owned()
}

/// Azure SQL logical servers and their databases, when `az` is logged in.
fn azure() -> Result<Vec<Found>, String> {
	az(&["account", "show", "-o", "none"]).map_err(|e| {
		if e.contains("not installed") { e } else { format!("az is not logged in (run `az login`): {e}") }
	})?;
	let servers = parse_servers(&az(&["sql", "server", "list", "-o", "json"])?)?;
	let mut out = Vec::new();
	for (name, fqdn, group) in servers {
		let dbs = az(&["sql", "db", "list", "--server", &name, "--resource-group", &group, "-o", "json"])
			.and_then(|j| parse_names(&j))
			.unwrap_or_default();
		let dbs: Vec<String> = dbs.into_iter().filter(|d| d != "master").collect();
		if dbs.is_empty() {
			out.push(azure_found(&name, &fqdn, &group, ""));
		}
		for db in dbs {
			out.push(azure_found(&name, &fqdn, &group, &db));
		}
	}
	Ok(out)
}

fn azure_found(name: &str, fqdn: &str, group: &str, db: &str) -> Found {
	Found {
		title: if db.is_empty() { fqdn.to_owned() } else { format!("{fqdn} / {db}") },
		detail: format!("Azure SQL · resource group {group}"),
		prefill: Prefill {
			name: if db.is_empty() { name.to_owned() } else { format!("{name} {db}") },
			host: fqdn.to_owned(),
			port: 1433,
			instance: None,
			database: db.to_owned(),
			auth: Auth::Entra,
		},
	}
}

/// `az sql server list` → (name, fully qualified domain name, resource group).
pub fn parse_servers(json: &str) -> Result<Vec<(String, String, String)>, String> {
	let v: Value = serde_json::from_str(json).map_err(|e| format!("az printed something else than JSON: {e}"))?;
	let text = |o: &Value, k: &str| o.get(k).and_then(Value::as_str).map(str::to_owned);
	Ok(v.as_array()
		.map(|a| {
			a.iter()
				.filter_map(|o| {
					Some((text(o, "name")?, text(o, "fullyQualifiedDomainName")?, text(o, "resourceGroup")?))
				})
				.collect()
		})
		.unwrap_or_default())
}

/// `az sql db list` → the names.
pub fn parse_names(json: &str) -> Result<Vec<String>, String> {
	let v: Value = serde_json::from_str(json).map_err(|e| format!("az printed something else than JSON: {e}"))?;
	Ok(v.as_array()
		.map(|a| a.iter().filter_map(|o| o.get("name").and_then(Value::as_str).map(str::to_owned)).collect())
		.unwrap_or_default())
}

/// The instances `host` announces on UDP 1434.
fn browser(host: &str) -> Result<Vec<Found>, String> {
	let addr = (host, 1434)
		.to_socket_addrs()
		.map_err(|e| format!("could not resolve {host}: {e}"))?
		.next()
		.ok_or_else(|| format!("could not resolve {host}"))?;
	let sock = UdpSocket::bind(if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })
		.map_err(|e| format!("SQL Browser: {e}"))?;
	sock.set_read_timeout(Some(Duration::from_millis(2000))).map_err(|e| e.to_string())?;
	// CLNT_UCAST_EX: every instance.
	sock.send_to(&[0x03], addr).map_err(|e| format!("SQL Browser: {e}"))?;
	let mut buf = vec![0u8; 65_535];
	let n = sock
		.recv(&mut buf)
		.map_err(|_| format!("no answer from SQL Browser at {host}:1434 (it may be off, or UDP 1434 is filtered)"))?;
	let found = parse_browser(&buf[..n], host);
	if found.is_empty() { Err(format!("SQL Browser at {host} listed no instances")) } else { Ok(found) }
}

/// The SQL Browser response: `0x05`, a length, then `ServerName;HOST;InstanceName;NAME;…;tcp;PORT;;…` per instance.
pub fn parse_browser(data: &[u8], host: &str) -> Vec<Found> {
	if data.len() < 3 || data[0] != 0x05 {
		return Vec::new();
	}
	let text = String::from_utf8_lossy(&data[3..]);
	text.split(";;")
		.filter_map(|block| {
			let parts: Vec<&str> = block.split(';').collect();
			let get = |key: &str| parts.chunks(2).find(|c| c.first() == Some(&key)).and_then(|c| c.get(1)).copied();
			let instance = get("InstanceName")?;
			let port = get("tcp").and_then(|p| p.parse::<u16>().ok());
			let version = get("Version").unwrap_or("");
			Some(Found {
				title: format!("{host}\\{instance}"),
				detail: format!("SQL Server {version}{}", port.map_or_else(String::new, |p| format!(" · tcp {p}"))),
				prefill: Prefill {
					name: format!("{host} {instance}"),
					host: host.to_owned(),
					// A connection with an instance finds its port through SQL Browser itself, so the port stays default.
					port: 1433,
					instance: Some(instance.to_owned()),
					database: String::new(),
					auth: Auth::Sql,
				},
			})
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn az_json_is_read_for_servers_and_databases() {
		let servers = parse_servers(
			r#"[{"name":"shop","fullyQualifiedDomainName":"shop.database.windows.net","resourceGroup":"rg1","location":"x"},{"name":"bad"}]"#,
		)
		.unwrap();
		assert_eq!(servers, [("shop".to_owned(), "shop.database.windows.net".to_owned(), "rg1".to_owned())]);
		assert_eq!(parse_names(r#"[{"name":"master"},{"name":"app"}]"#).unwrap(), ["master", "app"]);
		assert!(parse_servers("not json").is_err());
		assert_eq!(parse_servers("{}").unwrap(), []);
	}

	#[test]
	fn a_browser_answer_lists_every_instance_with_its_port() {
		let mut data = vec![0x05, 0, 0];
		data.extend_from_slice(
			b"ServerName;DB1;InstanceName;SQLEXPRESS;IsClustered;No;Version;15.0.2000.5;tcp;49670;;ServerName;DB1;InstanceName;PROD;IsClustered;No;Version;16.0.1000.6;np;\\\\DB1\\pipe\\x;;",
		);
		let found = parse_browser(&data, "db1.corp");
		assert_eq!(found.len(), 2);
		assert_eq!(found[0].prefill.instance.as_deref(), Some("SQLEXPRESS"));
		assert_eq!(found[0].prefill.port, 1433, "an instance's port is looked up at connect time");
		assert!(found[0].detail.contains("tcp 49670") && !found[1].detail.contains("tcp"));
		assert!(found[0].detail.contains("15.0.2000.5"));
		assert!(parse_browser(&[0x04, 0, 0], "h").is_empty());
	}
}
