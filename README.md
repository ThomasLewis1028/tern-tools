# tern-tools

Packages for [Tern](https://stencil.so/tern): plugins and a Surface Protocol app, kept in one repository and
installed one at a time. Take only the ones you want.

| Package | What it is | Install |
|---|---|---|
| [`plugins/run`](plugins/run) | JetBrains-style run configurations: `.tern/run.json`, an editor block, a picker, a reused run pane | `tern plugin install github.com/ThomasLewis1028/tern-tools/plugins/run` |
| [`tern-db`](tern-db) | A database client drawn natively in a Tern pane: PostgreSQL, SQL Server, Azure SQL and SQLite files; consoles, result tabs, row editing | the `db` plugin downloads it; or `cargo install --git https://github.com/ThomasLewis1028/tern-tools tern-db`; or a [release](https://github.com/ThomasLewis1028/tern-tools/releases) archive |
| [`plugins/db`](plugins/db) | Palette commands that open `tern-db`, and **Download tern-db** when it is not installed | `tern plugin install github.com/ThomasLewis1028/tern-tools/plugins/db` |

`tern plugin install github.com/OWNER/REPO/PATH` clones the default branch shallowly and installs only that folder.
There is no version pin in the URL; to install a tagged release, clone the tag and `tern plugin install ./plugins/<name>`
(each release also has a `<plugin>-<version>.zip` of the plugin folder: unzip it and install the directory).

`tern-db` needs Rust only to build. The result is one native binary with no runtime (TLS is rustls), so a built
binary can be copied to another machine of the same OS.

## Install from Tern

In Tern, open Preferences › Plugins › **Install…** and paste one of these (the same text works for
`tern plugin install`):

```text
github.com/ThomasLewis1028/tern-tools/plugins/run
github.com/ThomasLewis1028/tern-tools/plugins/db
```

`run` is complete as installed. `db` needs the `tern-db` program, which the Install box cannot copy, so the plugin gets
it itself: the first time you use **Open database…** (or any other database command) it offers **Download tern-db**.
That fetches the newest release for your OS from this repository's GitHub releases (plain github.com downloads, no API
calls, so no rate limit to hit), checks its SHA-256 against the `SHA256SUMS` published with it, and unpacks it into the
plugin's own data folder. Nothing else to install, no Rust.
**Update tern-db** in the palette does the same for a newer release. Downloads exist for Linux x86-64, Windows x86-64
(also runs on Windows on ARM) and macOS on Apple silicon; elsewhere build it with `cargo install` (see the
[plugin README](plugins/db/README.md)). The trust model is in [DEC-005](docs/decision-log.md) and DEC-006.

Both plugins check once a day for a newer version of themselves (and `db` for the `tern-db` it downloaded) and only ever
*offer* it: a toast, a `⬆` status segment and a palette command. See DEC-007.

## Working on it

```sh
cargo build --release            # the workspace: target/release/tern-db
cargo test
tern plugin link plugins/run     # use a plugin from the checkout; Tern reloads it on every save
tern plugin link plugins/db
```

Each package has its own README. Repository-wide decisions are in [docs/decision-log.md](docs/decision-log.md);
`tern-db` keeps its own in [tern-db/docs/decision-log.md](tern-db/docs/decision-log.md).

CI ([`ci.yml`](.github/workflows/ci.yml)) runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and
`cargo test` on Linux and Windows for every push to `main` and every pull request. The integration suites that need a
database, an sshd or a container are `#[ignore]`d and stay skipped there.

## Releasing

Each package is released on its own tag: `tern-db-v<version>`, `run-v<version>`, `db-v<version>`. The tag's version has
to equal the one in the package's manifest (`tern-db/Cargo.toml`, `plugins/run/plugin.toml`, `plugins/db/plugin.toml`),
or the workflow fails before building anything.

1. Bump `version` in the package's manifest (for `tern-db` also `cargo build` once so `Cargo.lock` follows), commit, push to `main`.
2. Tag that commit and push the tag:
   ```sh
   git tag tern-db-v0.1.0 && git push origin tern-db-v0.1.0
   ```
3. [`release.yml`](.github/workflows/release.yml) does the rest with the workflow's own `GITHUB_TOKEN`:
   * `tern-db-v…`: builds `tern-db` for `x86_64-unknown-linux-musl` (static), `x86_64-pc-windows-msvc` and
     `aarch64-apple-darwin`, checks each binary reports the tag's version, and publishes a GitHub Release with
     `tern-db-<version>-<target>.tar.gz` (`.zip` on Windows; each holds the binary, `LICENSE` and `README.md`), a
     `SHA256SUMS` file and generated notes, marked Latest. Each archive is also published unversioned
     (`tern-db-<target>.<ext>`), which gives the fixed `…/releases/latest/download/…` URLs the `db` plugin downloads from.
   * `run-v…` / `db-v…`: publishes a release with `<plugin>-<version>.zip`, the plugin folder, for a pinned copy; it is
     never marked Latest, so "Latest" always means the newest tern-db.
   A version with a suffix (`0.2.0-rc.1`) is published as a pre-release, and the `db` plugin never downloads those.

A plugin that changes how it uses `tern-db` should be released after the `tern-db` it needs, since **Download tern-db**
takes the newest published release.

## License

[MIT](LICENSE).
