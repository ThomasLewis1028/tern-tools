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
| Open SQLite file… | asks for the path of a SQLite database file and opens it alone in a tab, read-only, without saving a connection for it (`tern-db open-file`, tern-db 0.1.10 or newer) |
| Open Databases | a tab named Databases with every connection in the sidebar; when this session already has one, it is focused instead |
| Add database connection… | the add-connection form in a pane floated over the focused one; it closes when the form is done (tern-db 0.1.7 or newer for a clean close) |
| Manage database connections | the manage screen, floated the same way |
| Update tern-db | checks for a newer release and replaces the downloaded copy; named "Update tern-db to X" when one is known |
| Update Database plugin to X | only when a newer plugin version is known |
| Check for Database updates now (plugin and tern-db) | ignores the daily limit |
| Turn Database update checks off / on | |

## How it starts tern-db

Each command opens a new tab with a plain shell and, once that shell shows its prompt, types the `tern-db` command into it
(Tern can only start a command through the pane's shell, and a command line is parsed in that shell's language). The line is
written for the shell the pane really runs, taken from Settings › General › Shell and, when that is empty, from the pane:
bash, zsh, sh, dash and ksh, fish (3.1+), PowerShell 7 and Windows PowerShell 5.1, cmd.exe and nushell. On Windows, Git Bash
(and MSYS2 or Cygwin) get `C:/Users/…` paths and WSL gets `/mnt/c/…`. The tab stays a shell after `tern-db` exits, so you
see the prompt again; close the tab or type `exit`. See [DEC-008](../../docs/decision-log.md).

## Windows shells

The command is written for the shell the pane really runs, which is worked out when the shell is up (not when the tab is
made) from Settings › General › Shell, the pane's program and its working directory:

| Shell | How it is recognised | What is typed |
|---|---|---|
| **WSL** (`wsl.exe`, the distro's bash) | the setting or program is `wsl`/`wsl.exe`/`System32\bash.exe`, or the pane's directory is `\\wsl.localhost\…`, `\\wsl$\…`, `/mnt/c/…` or another POSIX path that is not a `/c/…` drive path | bash syntax, typing the Linux tern-db inside WSL ([WSL](#wsl), below) |
| **PowerShell 7 / Windows PowerShell 5.1** | program `pwsh`/`powershell` (with or without `.exe`, or a full path) | `& 'C:\…\tern-db.exe' add`, valid in both |
| **Git Bash / MSYS2 / Cygwin** | program `bash`, `sh`, `git-bash`, `mintty`… with a `C:\…` or `/c/…` directory | bash syntax with `C:/…` paths |
| **cmd.exe** | program `cmd` | `"C:\…\tern-db.exe" add` |

## WSL

A tab whose shell is WSL runs the **Linux build of tern-db inside WSL**, not `tern-db.exe`: a Windows program started from WSL
through interop gets pipes instead of a console, and nothing it writes reaches Tern ([DEC-011](../../docs/decision-log.md)).
The plugin decides this before the tab exists: from Settings › General › Shell when it names WSL (`wsl.exe`,
`wsl.exe -d Ubuntu`, `System32\bash.exe`), else, with the setting empty, from the pane that has focus. A distro named with
`-d` or `--distribution` is the one used, otherwise WSL's default.

- **Where it lives.** `tern-db` on WSL's PATH wins; otherwise the plugin's own copy, `~/.local/share/tern-db/bin/tern-db`
  inside WSL (ext4, not `/mnt/c`). Open database… offers "Download tern-db for WSL" when there is neither. The download is the
  Linux musl build, checked against SHA256SUMS on the Windows side like every other, unpacked with `tar.exe`, then copied in
  with `wsl.exe -e sh -c`. Only x86-64 WSL has a build.
- **Update tern-db** compares `wsl.exe -e … --version` with the newest release and replaces the copy in place (a running one
  keeps running). A tern-db you put on WSL's PATH is yours to update.
- **One connections list.** WSL's tern-db is given `--config /mnt/c/Users/<you>/AppData/Roaming/tern-db/connections.toml`,
  the file a native Windows tern-db uses (`%APPDATA%\tern-db\connections.toml`), so both see the same connections. Consoles,
  history and window state stay in WSL's own XDG folders (`~/.local/share/tern-db`).
- **Sign-in from WSL.** SQL logins, PostgreSQL passwords and Entra (`az login` inside WSL) work. **Windows (domain) sign-in does
  not yet**: that is the Windows build's SSPI. A PowerShell or cmd tab still runs `tern-db.exe` natively and can use it.
- **Passwords.** WSL has no Secret Service, so the plugin also installs the Windows `tern-db.exe` (the same download native Windows
  uses, into the plugin's Windows data folder) and tells the WSL tern-db where it is (`TERN_DB_WINDOWS_HELPER=/mnt/c/…`).
  "Remember password" then keeps SQL Server and PostgreSQL passwords in **Windows Credential Manager**, shared with a native
  tern-db.exe (tern-db 0.1.9 and newer; with an older one the prompt says there is nowhere to keep a password). "Update tern-db"
  updates both copies. `~/.pgpass` inside WSL works as usual.
- **Show shell detection** also says where tern-db runs in WSL, and its version.

When Tern reports nothing it can be recognised by, the plugin writes a line every Windows shell reads (an unquoted
`C:/…/tern-db.exe add`) if the path has nothing to quote, otherwise Windows PowerShell syntax, and says so with a toast. In
either case, **Settings › General › Shell** overrides the detection (use `wsl.exe`, `pwsh.exe` or a path to Git's
`bash.exe`). **Show shell detection** in the palette toasts what it saw (program, setting, directory) and what it chose; send
that when a shell is mis-detected.

## Getting tern-db

The plugin is only a launcher; the program is `tern-db`, a native binary. It looks for one in this order and uses the
first that runs `tern-db --version`:

1. your login shell's `PATH`
2. `~/.cargo/bin` (`%USERPROFILE%\.cargo\bin` on Windows; `$CARGO_HOME/bin` when that is set)
3. the copy the plugin downloaded, in its data folder (`<Tern state>/plugin-data/db/bin/<archive hash>/`)
4. the checkout's `target/release`, for development with `tern plugin link`

When none exists, every command offers **Download tern-db** instead of failing, and carries on with what you asked for
once it is installed. The download:

* downloads the unversioned archive for your OS and CPU (`tern-db-<target>.tar.gz` or `.zip`) and `SHA256SUMS` from
  `https://github.com/ThomasLewis1028/tern-tools/releases/latest/download/` with `curl`. These are plain github.com
  downloads: **no call to the GitHub API**, so the 60-requests-an-hour limit per IP does not apply (offices share it);
* compares the archive's SHA-256 with the one listed. A mismatch deletes the file and reports both sums; nothing is
  installed;
* unpacks it with `tar`, marks it executable, runs `--version` to see that it works here and which version it is, and
  records that.

Progress and errors show as toasts. Releases are built for:

| OS | CPU | Asset |
|---|---|---|
| Linux | x86-64 (fully static, any glibc or musl) | `tern-db-<version>-x86_64-unknown-linux-musl.tar.gz` |
| Windows 10+ | x86-64 (Windows on ARM runs it emulated) | `tern-db-<version>-x86_64-pc-windows-msvc.zip` |
| macOS | Apple silicon | `tern-db-<version>-aarch64-apple-darwin.tar.gz` |

Needs `curl` and `tar` on the machine (Linux and macOS have them; Windows 10 and later ship `curl.exe` and `tar.exe` in
`System32`, which the plugin uses by full path), plus `sha256sum` or `shasum` (Unix) or `certutil` (Windows).
For another OS or CPU, build it: `cargo install --git https://github.com/ThomasLewis1028/tern-tools tern-db`.

**Update tern-db** reads the newest version from the redirect of `https://github.com/ThomasLewis1028/tern-tools/releases/latest`
(headers only, still no API) and replaces the downloaded copy when that is newer, keeping nothing of the old one. Only if
that release is not a tern-db one (or has no unversioned assets, as releases before 0.1.2 do not) does the plugin use the
REST API: `gh api` first when `gh` is installed and logged in, else anonymously, where a rate limit is reported with the
time it lifts. When the `tern-db` in use is not the downloaded copy (one on your `PATH`, from cargo, or the checkout's), it
says so and leaves it alone: update that one the way you installed it. Tabs that are already open keep running the
version they started with.

What the download trusts, and what it does not protect against, is in
[DEC-005](../../docs/decision-log.md#dec-005---the-db-plugin-downloads-tern-db-from-github-and-checks-it-against-the-releases-sums) and
[DEC-006](../../docs/decision-log.md#dec-006---the-db-plugin-downloads-from-githubcom-urls-not-the-rest-api); the update checks are [DEC-007](../../docs/decision-log.md#dec-007---update-checks-offer-and-never-install).

## Update checks

Once a day at most (when Tern starts, or on the first command of the day) the plugin looks, quietly and in the
background, for a newer version of this plugin and for the tern-db it downloaded. It never installs anything by itself: a newer version is offered with a toast
(once per version), a clickable `⬆ …` segment in the status bar (place the **Plugin segments** widget with Edit widgets…)
and a palette command named for the version.

* **tern-db** is checked only when the copy in use is the one this plugin downloaded: the same redirect of `https://github.com/ThomasLewis1028/tern-tools/releases/latest` that **Update tern-db** reads (headers only, no API). A `tern-db` from your `PATH`, cargo or the checkout is never checked or offered.
* **This plugin** is checked with `git ls-remote --tags` (git's own https protocol, not the GitHub REST API) for tags
  `db-v<x.y.z>`; pre-release tags are ignored. **Update Database plugin to X** runs
  `tern plugin install --force github.com/ThomasLewis1028/tern-tools/plugins/db` through the `tern` found in `TERN_EXE`, on
  `PATH` or in the usual install places; the plugin reloads and says "updated to X". That installs the repository's
  current default branch, which can be newer than the tag. It needs `git`.
* Only copies installed from git are checked (the ones with a `.tern-origin.json`, which Install… and `tern plugin install`
  write). A copy made with `tern plugin link`, or copied by hand, never checks and never offers anything.
* **Check for … updates now** ignores the daily limit and also says when everything is up to date.
  **Turn … update checks off / on** stops the daily check (the manual one still works). The setting and the last check time
  live in the plugin's data folder (`kv.json`).

## Connections

`tern-db` keeps its connections, ssh tunnels and passwords itself, in `~/.config/tern-db/connections.toml`; see its
[README](../../tern-db/README.md). On Windows the plugin writes the tab's command line for the shell the pane runs; in WSL see [WSL](#wsl).

## For tests

`TERN_DB_TEST_WSL=/path/to/fake-wsl.exe` makes every pane count as WSL on any OS and runs that script where `wsl.exe` would run (it gets `[-d NAME] -e COMMAND ARGS…` and should run the command locally).

`TERN_DB_GITHUB_API` (replaces `https://api.github.com`) and `TERN_DB_GITHUB_WEB` (replaces `https://github.com`), set in
Tern's environment, let a local stand-in server play GitHub over plain http. Either one also skips `gh`. For the update checks: `TERN_TOOLS_REPO_URL` (replaces the repository URL for `git ls-remote`) and
`TERN_TOOLS_PLUGIN_SOURCE` (a directory with one folder per plugin, replacing the install source). Nothing else reads them.
