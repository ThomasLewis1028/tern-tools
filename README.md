# tern-tools

Packages for [Tern](https://stencil.so/tern): plugins and a Surface Protocol app, kept in one repository and
installed one at a time. Take only the ones you want.

| Package | What it is | Install |
|---|---|---|
| [`plugins/run`](plugins/run) | JetBrains-style run configurations: `.tern/run.json`, an editor block, a picker, a reused run pane | `tern plugin install github.com/ThomasLewis1028/tern-tools/plugins/run` |
| [`tern-db`](tern-db) | A database client drawn natively in a Tern pane: PostgreSQL, SQL Server and Azure SQL; consoles, result tabs, row editing | `cargo install --git https://github.com/ThomasLewis1028/tern-tools tern-db` |
| [`plugins/db`](plugins/db) | Palette commands that open `tern-db` (needs the `tern-db` binary) | `tern plugin install github.com/ThomasLewis1028/tern-tools/plugins/db` |

`tern plugin install github.com/OWNER/REPO/PATH` clones the default branch shallowly and installs only that folder.
There is no version pin in the URL; to install a tagged release, clone the tag and `tern plugin install ./plugins/<name>`.
The repository is private for now: installing needs access to it and a git credential helper for https
(`gh auth setup-git`), because Tern runs git with prompts off.

`tern-db` needs Rust only to build. The result is one native binary with no runtime (TLS is rustls), so a built
binary can be copied to another machine of the same OS.

## Working on it

```sh
cargo build --release            # the workspace: target/release/tern-db
cargo test
tern plugin link plugins/run     # use a plugin from the checkout; Tern reloads it on every save
tern plugin link plugins/db
```

Each package has its own README. Repository-wide decisions are in [docs/decision-log.md](docs/decision-log.md);
`tern-db` keeps its own in [tern-db/docs/decision-log.md](tern-db/docs/decision-log.md).

Releases are tagged per package: `run-v0.1.0`, `db-v0.1.0`, `tern-db-v0.1.0`.

## License

[MIT](LICENSE).
