# db

A [Tern](https://stencil.so/tern) plugin, part of [tern-tools](../../README.md): palette commands that open
[`tern-db`](../../tern-db), the database client, in a tab. It also gets `tern-db` for you when it is not installed.

```text
github.com/ThomasLewis1028/tern-tools/plugins/db      paste into Preferences › Plugins › Install…
```

or `tern plugin install github.com/ThomasLewis1028/tern-tools/plugins/db`; from a checkout, `tern plugin link plugins/db`.

| Command | Does |
|---|---|
| Open database… | picker over the connections `tern-db list --json` knows, then opens the chosen one in a new tab; its last rows add and manage connections |
| Open tern-db | a new tab with every connection in the sidebar |
| Add database connection… | a tab with the add-connection form |
| Manage database connections | a tab with the manage screen |
| Update tern-db | checks for a newer release and replaces the downloaded copy |

## Getting tern-db

The plugin is only a launcher; the program is `tern-db`, a native binary. It looks for one in this order and uses the
first that runs `tern-db --version`:

1. your login shell's `PATH`
2. `~/.cargo/bin` (`%USERPROFILE%\.cargo\bin` on Windows; `$CARGO_HOME/bin` when that is set)
3. the copy the plugin downloaded, in its data folder (`<Tern state>/plugin-data/db/bin/<version>/`)
4. the checkout's `target/release`, for development with `tern plugin link`

When none exists, every command offers **Download tern-db** instead of failing, and carries on with what you asked for
once it is installed. The download:

* asks the GitHub API for the repository's newest release whose tag starts `tern-db-v` (pre-releases are skipped), one
  request per command and never in the background;
* picks the archive for your OS and CPU, downloads it and the release's `SHA256SUMS` with `curl`, and compares
  the archive's SHA-256 with the one listed. A mismatch deletes the file and reports both sums; nothing is installed;
* unpacks it with `tar`, marks it executable, runs `--version` to see that it works here, and records the version.

Progress and errors show as toasts. A GitHub rate limit (60 unauthenticated API requests an hour per address) says when
it lifts. Releases are built for:

| OS | CPU | Asset |
|---|---|---|
| Linux | x86-64 (fully static, any glibc or musl) | `tern-db-<version>-x86_64-unknown-linux-musl.tar.gz` |
| Windows 10+ | x86-64 (Windows on ARM runs it emulated) | `tern-db-<version>-x86_64-pc-windows-msvc.zip` |
| macOS | Apple silicon | `tern-db-<version>-aarch64-apple-darwin.tar.gz` |

Needs `curl` and `tar` on the machine (Linux and macOS have them; Windows 10 and later ship `curl.exe` and `tar.exe` in
`System32`, which the plugin uses by full path), plus `sha256sum` or `shasum` (Unix) or `certutil` (Windows).
For another OS or CPU, build it: `cargo install --git https://github.com/ThomasLewis1028/tern-tools tern-db`.

**Update tern-db** compares the newest release with the downloaded copy and replaces it when newer, keeping nothing of
the old one. When the `tern-db` in use is not the downloaded copy (one on your `PATH`, from cargo, or the checkout's), it
says so and leaves it alone: update that one the way you installed it. Tabs that are already open keep running the
version they started with.

What the download trusts, and what it does not protect against, is in
[DEC-005](../../docs/decision-log.md#dec-005---the-db-plugin-downloads-tern-db-from-github-and-checks-it-against-the-releases-sums).

## Connections

`tern-db` keeps its connections, ssh tunnels and passwords itself, in `~/.config/tern-db/connections.toml`; see its
[README](../../tern-db/README.md). On Windows the plugin writes the tab's command line for PowerShell, which is the shell
Tern starts there.

## For tests

`TERN_DB_GITHUB_API`, set in Tern's environment, replaces `https://api.github.com` and lets assets come over plain http,
so a local stand-in server can play GitHub. Nothing else reads it.
