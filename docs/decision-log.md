# Decision Log

Append-only. Format and rules: the `decision-log` skill. `tern-db` keeps its own log in
[tern-db/docs/decision-log.md](../tern-db/docs/decision-log.md).

## DEC-001 - One repository, packages installed one at a time

**Date:** 2026-12-11
**Status:** Decided

The Tern plugins and apps Thomas writes for general use live in one repository, `tern-tools`: each plugin in
`plugins/<name>/` with its own `plugin.toml` and README, each app (now `tern-db`) as a member of one Cargo workspace.
Plugins install by folder (`tern plugin install github.com/ThomasLewis1028/tern-tools/plugins/<name>`), `tern-db` with
`cargo install --git … tern-db`. Releases are tagged per package (`run-v…`, `db-v…`, `tern-db-v…`). MIT licensed, so
coworkers can use them. The repository is private for now.

**Why:** Thomas uses these at work as well as at home, and wants them in one tidy place without making anyone take all
of them. Tern installs a subfolder of a GitHub repository natively (Stencil's own `tern-sdk` ships its examples that
way), and Cargo installs one member of a workspace from git, so one repository costs a user nothing extra.

**Alternatives considered:** Keeping `run` in `omp-kit` beside `dotnet-test` - rejected; `omp-kit` is Thomas's
personal setup, and a coworker would have to take all of it. A repository per package (as `tern-navi` is) - rejected
for now; more repositories to keep in step for no gain while one person maintains them. Public now - deferred; Thomas
chose private for the moment.

**Consequences:** A folder install always takes the tip of the default branch (Tern has no ref in the URL), so `main`
must stay installable; pinning means cloning a tag and installing the folder. While the repository is private, a
folder install needs access plus an https credential helper (`gh auth setup-git`): Tern runs git with prompts off, and
a full ssh URL installs only from the repository root. `dotnet-test` stays in `omp-kit` because it depends on the
`dotnet` shell function `omp-kit` exports (`omp-kit` DEC-008). `tern-navi` stays its own public repository.

## DEC-002 - Tern run configurations: repo files, a native editor block, a reused shell pane

**Date:** 2026-12-10
**Status:** Decided

The `run` Tern plugin (`plugins/run`) gives a project JetBrains-style run
configurations. They live in the repo as `<root>/.tern/run.json` (name,
program, args, cwd, env, before), edited through a native Tern block
(`run.configs`) as well as by hand. A configuration runs in one ordinary shell
pane per project and name: the first run splits a pane below the one you were
in, every later run reuses it (interrupting a command still running there),
and the line it types is `cd` + `clear` + the `before` command + the program.
Which configuration is selected, and which pane belongs to which, is private
per-machine state in the plugin's `tern.kv`, not in the file.

**Why:** Thomas wants to drop the JetBrains subscription, and Rider's run configs
(Godot Player and Editor, a build before launch, `dotnet run` for the lab
tools) are what he uses most. A file in the repo travels with the project,
diffs cleanly and is the same on every machine; a shell pane keeps scrollback,
Ctrl+C and bash functions (the exported `dotnet` wrapper from `omp-kit` DEC-008), so
nothing about the program's environment changes. A block gives the form,
validation and Duplicate/Delete that Rider's dialog has, over the same file,
and the window half's picker and status segment need no UI of their own.

**Alternatives considered:** A private per-machine store (`tern.kv` only) -
rejected; the configurations are about the project, and two machines would
drift. JSON-only editing - rejected; a hand-edited file has no validation
until it fails, no Add from detected projects, and no Duplicate. A dedicated
Run tab or tool window - rejected; a pane below the code reuses the splits,
focus handling and scrollback Tern already has, and a tab would pull the
output away from the code. A separate repo for the plugin - superseded by DEC-001; first recorded in `omp-kit` as DEC-019, when the plugin
lived there beside `dotnet-test`.

**Consequences:** `.tern/run.json` is a new file in a project. It is
per-user, so ignore it (the plugin README shows a global ignore). The window half reads the local disk, so a pane on a remote host
is not a project there. Tern's keymap already takes Shift+F10 and Ctrl+F2, so
the defaults are Ctrl+Shift+F10 (run), Alt+Shift+F10 (pick) and Alt+Shift+F2
(stop); the JetBrains chords bind through `settings.json` `keybinds`. A saved
pane id that is reused by Tern for another terminal would be typed into, so a
restart that renumbers panes forgets them at window start. Debugging, remote
panes and Node, Python or Make detection are not part of it.
## DEC-003 - The repository is public

**Date:** 2026-12-11
**Status:** Decided (supersedes the "private for now" part of DEC-001)

`tern-tools` is a public GitHub repository.

**Why:** Thomas wants to share the packages with coworkers and others directly. Public makes every install line in the
READMEs work as written: Tern's folder install clones over https with prompts off, which a private repository fails
without a credential helper, and `cargo install --git` needs no access either.

**Alternatives considered:** Staying private and handing out access plus `gh auth setup-git` - rejected; every
coworker would need repository access and a credential helper before the first install.

**Consequences:** Everything committed is world-readable, so a secret scan runs before every push; the first one
(grep-based, gitleaks is not installed) found nothing. Homelab names in examples were replaced with generic ones.


## DEC-004 - CI on every push, releases per package tag, tern-db as static musl, SHA256SUMS beside it

**Date:** 2026-12-11
**Status:** Decided

Two GitHub Actions workflows. `ci.yml` runs on pushes to `main` and on pull requests: `cargo fmt --check`,
`cargo clippy --all-targets --locked -- -D warnings` and `cargo test --locked` on `ubuntu-latest` and `windows-latest`
(MSVC), with the cargo registry and `target/` cached. The `#[ignore]`d integration suites (they need PostgreSQL, SQL
Server, an sshd or a container) stay skipped. `release.yml` runs on the tags `tern-db-v*`, `run-v*` and `db-v*`; a first
job fails the run unless the tag's version equals the version in that package's manifest (`tern-db/Cargo.toml`,
`plugins/run/plugin.toml`, `plugins/db/plugin.toml`), and a suffix (`-rc.1`) makes a pre-release.

* **`tern-db-v<semver>`** builds release binaries for `x86_64-unknown-linux-musl`, `x86_64-pc-windows-msvc` and
  `aarch64-apple-darwin`, runs each and requires `tern-db --version` to print the tag's version, and publishes
  `tern-db-<version>-<target>.tar.gz` (`.zip` on Windows), each holding the binary, `LICENSE` and `README.md`, plus a
  `SHA256SUMS` file (`sha256sum` format, one line per archive) and generated notes.
* **`run-v…` / `db-v…`** publish `<plugin>-<version>.zip`, the plugin folder, for a pinned copy to install as a directory.
* Permissions: workflows default to `contents: read`; only the two publishing jobs get `contents: write`. The only
  credential is the run's `GITHUB_TOKEN`; no other secrets exist. Actions are pinned to major tags (`actions/checkout@v4`,
  `cache@v4`, `upload-artifact@v4`, `download-artifact@v4`), and the toolchain comes from the runner's own `rustup`, so no
  third-party action runs with the token.

**Why musl for Linux:** `tern-db` has no C library dependency besides what `ring` compiles itself (TLS is rustls, the
keyring is `zbus`), so a fully static binary costs nothing and runs on any distribution whatever its glibc, which a
coworker's machine or a container may not match. Built in a `rust:1-bookworm` container with `musl-tools` it compiled
cleanly on the first try (about 25 s with a warm registry), came out as a 14 MB `static-pie` executable, and printed its
version and ran `list --json` on this (glibc) host. The gnu-on-ubuntu-22.04 fallback was therefore not needed.

**Why a checksum file and a fixed asset name:** the `db` plugin (DEC-005) finds the asset for an OS and CPU by name and
verifies it against `SHA256SUMS`, so the names `tern-db-<version>-<target>.<ext>` and the sums file are an interface,
not an accident of the workflow: changing either breaks every installed plugin's download.

**Alternatives considered:**
* gnu Linux build on an old Ubuntu - kept only as the fallback; static is strictly more portable and needed no changes.
* A pre-built binary inside the plugin folder (so the Install box alone would do) - rejected: three platform binaries
  of 10+ MB each in a git repository, copied into every install and watched by Tern for changes.
* Release-please or cargo-dist - rejected for now: three packages tagged by hand is a small, readable workflow, and
  both would need changes to follow the per-package tags.
* Bicep (suggested earlier) - not applicable: it is Azure infrastructure-as-code, not a CI system.

**Consequences:** macOS is Apple silicon only; there is no Intel Mac, Linux aarch64 or Windows ARM64 build (Windows on
ARM runs the x86-64 binary emulated). Binaries are not code-signed or notarized. A binary fetched with `curl` carries
neither macOS's quarantine attribute nor Windows' mark-of-the-web, so Gatekeeper and SmartScreen should not intervene
for the plugin's download; a browser-downloaded archive will be flagged, and the user has to allow it. Only a real
GitHub run can prove the Windows and macOS builds and Windows clippy; the Linux fmt/clippy/test and the musl build were
run locally in containers. A version bump in `tern-db/Cargo.toml` needs a `cargo build` so `Cargo.lock` follows, or the
`--locked` release build fails.

## DEC-005 - The db plugin downloads tern-db from GitHub and checks it against the release's sums

**Date:** 2026-12-11
**Status:** Decided; the "one request to the REST API" part is superseded by DEC-006

Tern's Install box copies a plugin folder and nothing else, so the `db` plugin (0.2.0) gets the `tern-db` binary itself.
It looks for one on the login shell's `PATH`, in `~/.cargo/bin`, in its own downloaded copy
(`<plugin data>/bin/<version>/`, recorded in `tern.kv`) and in the checkout's `target/release`, in that order. With none,
every db command offers **Download tern-db**; **Update tern-db** replaces the downloaded copy with a newer release and
leaves a `PATH`, cargo or checkout copy alone, saying so.

The download is: one request to `GET /repos/ThomasLewis1028/tern-tools/releases` (never polled, one per command;
403/429 are reported as a rate limit with the reset time); the highest `tern-db-v<x.y.z>` release that is not a draft or
pre-release; `curl` for the archive and for `SHA256SUMS` (Tern's `tern.fetch` caps a body at 16 MiB and cannot write a
file), only over https from `https://github.com/ThomasLewis1028/tern-tools/releases/download/…` with redirects limited
to https; the archive's SHA-256 (`sha256sum`, else `shasum -a 256`; `certutil -hashfile`, else PowerShell
`Get-FileHash`) compared with its line in `SHA256SUMS`; `tar` to unpack (on Windows the System32 `tar.exe` and
`curl.exe` by full path, since Git for Windows puts a GNU `tar` that cannot read zip ahead of them); `chmod +x`; and
a final `tern-db --version` that must equal the release's version. A mismatch, a missing sum, a failed unpack or a
binary that will not run deletes what was fetched, installs nothing and shows the reason. Each version has its own
directory, so a running tab's binary is never overwritten (Windows cannot replace a running `.exe`); older ones are
removed after a successful install.

**Trust model:** the binary is trusted exactly as far as GitHub's release assets of this repository and TLS to
github.com are. The checksum comes from the same release as the archive, so it catches a truncated or corrupted download
and a mirror or proxy that alters only the archive, and it makes a half-finished upload fail loudly. It does **not**
protect against someone who can publish a release or edit its assets (they can replace the sums too), against a
compromised GitHub account or Actions run, or against a TLS interception that the operating system's trust store
accepts. There is no signature, no pinned key and no reproducible-build check. This is the same trust a user places in
`cargo install --git` or in the plugin itself, whose Lua runs with the user's account. The plugin runs only the file it
extracted, only after the check, and only a copy under its own data folder.

**Why:** a coworker without Rust has to get a working database client from one pasted line. Pre-releases are skipped so a
`-rc` tag never reaches someone who just asked for the newest.

**Alternatives considered:**
* Verifying a detached signature (minisign, Sigstore) - rejected for now: it needs a key to guard and a verifier on every
  machine, for a small private audience; the sums file leaves room to add one later.
* `tern.fetch` for the archive - rejected: 16 MiB cap and no file output.
* An update check at startup - rejected: it would be polling GitHub; the user asks.
* Overwriting one `bin/tern-db` in place - rejected: breaks on Windows while a tab runs it, and a failed download would
  leave nothing.

**Consequences:** `TERN_DB_GITHUB_API` (tests only) points the plugin at a stand-in server and relaxes the https and host
checks; nothing else reads it. No download exists for platforms DEC-004 does not build, and the plugin says so with the
`cargo install` line. Unauthenticated GitHub API use is limited to 60 requests an hour per address, which a shared office
IP can exhaust; the message says when it lifts.

## DEC-006 - The db plugin downloads from github.com URLs, not the REST API

**Date:** 2026-12-11
**Status:** Decided (supersedes the API use in DEC-005)

Thomas's first real "Download tern-db" failed with "GitHub's API rate limit is used up". The unauthenticated REST API
allows 60 requests an hour per IP, and that budget is shared by everything behind one NAT, so an office would hit it too.
The normal path no longer calls `api.github.com` at all.

* **Release workflow:** each tern-db release also publishes unversioned copies of its archives, `tern-db-<target>.tar.gz`
  or `.zip`, next to the versioned ones, all listed in the one `SHA256SUMS`. That gives a fixed URL per platform:
  `https://github.com/ThomasLewis1028/tern-tools/releases/latest/download/tern-db-<target>.<ext>` and
  `.../latest/download/SHA256SUMS`. `latest` is the release carrying GitHub's Latest badge; the plugin releases are
  created with `--latest=false` and tern-db releases with `--latest`, so it always means the newest tern-db.
* **Download:** `curl` fetches `SHA256SUMS` and the unversioned archive from those URLs (github.com web and CDN downloads
  have no 60/h limit), the SHA-256 is checked as before, the archive is unpacked into `bin/<first 12 hex of its hash>/`
  and `tern-db --version` says which version it is; that is what `tern.kv` records. The version is not known in advance
  any more, so the directory is named by the hash.
* **Update:** the newest version is read from the redirect of `https://github.com/ThomasLewis1028/tern-tools/releases/latest`
  (`curl --head`, not followed; the `location` header ends in `/releases/tag/tern-db-v<x.y.z>`). Newer than the
  downloaded copy: download as above. Not newer: "up to date", with no download.
* **Fallback to the REST API**, only when the web path cannot answer: the redirect names a tag that is not `tern-db-v…`
  (someone forgot `--latest=false`), or `latest/download/SHA256SUMS` is a 404 for the same reason. Then the plugin uses the
  versioned assets from `GET /repos/…/releases` as in DEC-005: through `gh api` first when `gh` is installed and
  `gh auth status` succeeds (5000 an hour), else anonymously, with the rate-limit message. A network failure is not a
  reason to fall back; it is reported.

**Trust model:** unchanged from DEC-005 (github.com over https, checksum from the same release). One difference: the
version is no longer pinned before the download. A release published between the sums download and the archive download
fails the checksum and nothing is installed; retrying works. The `gh` fallback uses the user's own GitHub login for a
read-only listing of public releases; nothing is sent beyond that.

**Alternatives considered:** Asking the user for a token - rejected: the point is a zero-setup first run. Hosting the
binaries elsewhere - rejected: one more thing to run and trust. Keeping the API and only improving the message -
rejected: the failure is the normal path for shared IPs.

**Consequences:** Releases made before this change (tern-db 0.1.1 and earlier) have no unversioned assets, so against
them the download falls back to the API; it works again from the first release built with this workflow. `TERN_DB_GITHUB_WEB`
(tests only, beside `TERN_DB_GITHUB_API`) points the web URLs at a stand-in server and allows plain http; either variable
set also skips `gh`.

## DEC-007 - Update checks offer and never install

**Date:** 2026-12-11
**Status:** Decided

The `db` and `run` plugins (db 0.2.2, run 0.1.1) look for newer versions themselves, because Tern has no update command
and users otherwise stay on whatever they first installed. They only ever **offer**; nothing is downloaded or installed
until the user runs the command.

* **When:** at most once every 24 hours per machine (`last_check` in the plugin's `tern.kv`), started asynchronously on
  `window_start`, by a timer right after the plugin loads (a reload does not emit `window_start`) and on a plugin
  command, in case neither fired. A failed check (offline, no `git`) is silent, logged at debug, and retried after an
  hour. A `Check for … updates now` command ignores the window and reports "up to date" too. Per plugin, `Turn update
  checks off / on` stores a flag in `tern.kv` (default on) that stops the scheduled checks only.
* **The binary (db only):** only the copy the plugin downloaded, and only when it is the one in use; a `PATH`, cargo or
  checkout `tern-db` is never checked or offered. The check is the web one from DEC-006: the redirect of
  `releases/latest` read with `curl --head`, parsed for `tern-db-v<semver>`. No REST API, so no rate limit.
* **The plugin itself:** `git ls-remote --tags <repo> 'refs/tags/<package>-v*'` (git's own protocol over https, not
  the REST API); the highest plain `x.y.z` tag is compared with `version` in the plugin's own `plugin.toml`, because
  `tern.plugin` does not expose it. Pre-release tags are ignored.
* **Origin gate:** only a copy with `.tern-origin.json` next to `plugin.toml` (written by `tern plugin install` from git)
  checks or offers anything. A linked development copy, or one copied by hand, skips everything.
* **The offer:** one toast per new version (the last notified version is stored, so it is not repeated daily), a status
  segment `⬆ tern-db X` / `⬆ <package> plugin X` that runs the update when clicked (the user has the Plugin segments
  widget placed), and a palette command whose title carries the version ("Update tern-db to X", "Update Database plugin
  to X"). Toasts have no buttons (`cx:toast(level, text, sub)` takes text only), so the segment and the palette are the
  actions.
* **Updating the plugin:** `tern plugin install --force github.com/ThomasLewis1028/tern-tools/plugins/<package>`
  through `tern.process`, with `tern` found from `TERN_EXE`, then the login shell's `PATH`, then the usual places per OS
  (each candidate is run with `--version`). Failures are shown verbatim. The install reloads the plugin, so the toast
  after success may never be seen: the running VM records the installed version in `tern.kv` and the new VM's first timer
  says "updated to X". The install takes the default branch's current contents, which can be ahead of the tag.
* **One shared file:** `lib/updates.luau` is the same in `plugins/db` and `plugins/run`, since each installs alone. CI
  fails when the two copies differ.

**Why offer-only:** a plugin that replaces its own code or a binary behind the user's back is a surprise on a work
machine, and the one-line install already exists; the cost of asking is one click.

**Why not the REST API:** DEC-006: 60 requests an hour per IP, shared by a whole office. `git ls-remote` and the
`releases/latest` redirect are ordinary github.com requests.

**Alternatives considered:** Checking on every start - rejected: a network call per launch for nothing. A background
timer that keeps polling - rejected: once a day is the whole point. Auto-installing patch releases - rejected: see
above. Reading the version from the API - rejected: rate limits. Comparing the commit instead of a tag - rejected:
`main` moves between releases, and the tags are the releases.

**Consequences:** Only a real Tern shows how `TERN_EXE` and the `tern` lookup behave on Windows and macOS; the candidate
list for those is a guess. The offered "plugin X" is a tag, while the install brings the branch tip. A plugin installed
by `tern plugin install ./dir` has no origin file and is never checked. The test-only variables are
`TERN_TOOLS_REPO_URL` and `TERN_TOOLS_PLUGIN_SOURCE`.

## DEC-008 - Command lines are written for the shell the pane runs

**Date:** 2026-12-11
**Status:** Decided

On Thomas's Windows laptop "Add database connection…" printed `-bash: syntax error near unexpected token '&'`: db 0.2.2
opened its tab with `Launch.command = "& 'C:\…\tern-db.exe' add"`, PowerShell syntax, because it assumed PowerShell on
Windows. Tern runs a `Launch.command` through the user's shell (Settings › General › Shell; he uses Git Bash), so the
plugin has to write the line in that shell's language. The run plugin typed POSIX-only lines (`cd 'x' && clear &&
K='v' 'prog'`) and had the same flaw. Both now build lines with `lib/shell.luau` (the same file in both plugins, checked by
CI; pure, so it is unit-tested with the standalone Luau CLI in `tests/luau/shell_test.luau`).

* **Families:** `posix` (bash, zsh, sh, dash, ksh), `fish`, `pwsh` (PowerShell 7: `&`, `&&`), `powershell` (5.1: no `&&`,
  steps chained as `a; if ($?) { b }`), `cmd`, `nu`. Quoting is per family (fish keeps `\\` and `\'` special in single
  quotes; PowerShell also doubles typographic quotes; cmd uses argv-style double quotes; nu falls back to escaped double
  quotes). Environment: a `K=v` prefix for posix and fish (so functions and aliases still apply), a scoped
  save/set/restore block for PowerShell, `set` for cmd, `with-env` for nu.
* **Paths on Windows for posix-family shells:** Git Bash, MSYS2 and Cygwin get `C:/Users/x` (accepted by all three and by the
  Windows executable), WSL gets `/mnt/c/Users/x`; a path that is not a Windows path is left alone.
* **Detecting the shell, not guessing from the OS:** the plugin opens a tab with no command (a plain shell), reads the shell
  from Settings › Shell, else the pane's `program`, and types the line with `cx:run` once the pane is `at_prompt` (the run
  plugin's existing pattern; ten seconds at most). In testing a pane running fish or pwsh reported `program = "bash"`, so
  the setting comes first. The tab stays a shell after `tern-db` exits. Tern documents no way to start a program without a
  shell (`Launch.command` is a shell command line; `Launch.block` is for plugin blocks only), so this is the way.
* **Linux output unchanged:** for bash and zsh the lines are byte-for-byte what they were (the db line now sits in a typed
  line instead of `Launch.command`; the run line is identical), which the unit tests pin.

**Alternatives considered:** Guessing by OS with a PowerShell/POSIX switch - rejected: it is what broke. Wrapping in
`powershell -Command` or `bash -c` - rejected: it needs to know the shell anyway, and nests another quoting layer.
`cx.settings` alone - rejected: empty means the login shell, which only the pane knows.

**Consequences:** Only a real Windows Tern shows Git Bash's `program` value, the ConPTY and PSReadLine behaviour of a typed
line, `Settings › Shell` spellings, and how WSL reports itself. PowerShell was verified on Linux by running the generated lines with `pwsh -Command` and by typing a test line with `cx:run` into a
pwsh pane (it executed).
The run plugin's project and path logic (`util.*`) is still POSIX-minded: its `.tern/run.json` `before` and `args`
are the user's own text, and `${root}` substitution quotes POSIX-style.

## DEC-009 - Detect the shell when it is up, and tell WSL from Git Bash by the directory

**Date:** 2026-12-11
**Status:** Decided (refines DEC-008)

db 0.2.3 still typed PowerShell syntax into bash on Thomas's work laptop. It computed the shell target right after
`new_tab`, before the shell had started: `PaneInfo.program` is empty or the launcher then, and the Windows fallback was
PowerShell. His Tern runs **WSL** (`wsl.exe`, the distro's bash), and his coworkers use PowerShell; Git Bash and cmd come
after those.

* **When:** the target is computed in the ready poll (`at_prompt`), from what the pane reports then, in db for every tab and
  in run for every newly split pane. The line is built there.
* **WSL vs Git Bash:** both report `bash`. The flavor comes from every signal: Settings › Shell or the program saying
  `wsl`/`wsl.exe`/`System32\bash.exe`, or the pane's directory (`shell.cwd_kind`): `\\wsl.localhost\…`, `\\wsl$\…`,
  `/mnt/c/…` and other POSIX paths that are not `/c/…` mean WSL; `C:\…`, `/c/…`, `/cygdrive/…` mean Git Bash/MSYS/Cygwin.
  WSL gets `/mnt/c/…` paths (tern-db.exe runs through interop), Git Bash `C:/…`.
* **Unknown shell on Windows:** no longer PowerShell by default. If the directory looks like WSL's it is taken for WSL's
  bash. Otherwise a line every shell reads is tried: an unquoted forward-slash program path and words with nothing to
  quote (`C:/Users/x/tern-db.exe add`), valid in bash, PowerShell 5 and 7 and cmd.exe, but not in WSL (hence the cwd check
  first). Only when something needs quoting (a user name with a space, a connection name with spaces) or the line needs `cd`
  and `&&` (every run line) does it use Windows PowerShell syntax, with a toast to set Settings › General › Shell.
* **Names recognised as posix:** `bash`, `bash.exe`, `sh.exe`, `-bash`, `git-bash.exe`, `mintty`, `msys2_shell`, and any path
  to them; PowerShell as `pwsh`/`powershell` with or without `.exe`.
* **Diagnostics:** `Show shell detection` in each plugin's palette toasts the program, setting and directory it saw and the
  family and flavor it chose; the choice is also logged at debug level when a line is typed.

**Consequences:** A WSL pane whose directory Tern still reports as a Windows path (before the shell's first prompt report)
and whose setting is empty would be read as Git Bash; the setting `wsl.exe` fixes that, and the detection toast shows what
happened. The polyglot form is untested in cmd.exe (forward-slash program path) and on Windows altogether.

## DEC-010 - tern-db speaks TSP over pipes for WSL (`--tsp-stdio`)

**Date:** 2026-12-11
**Status:** Decided; the plugin's use of it is superseded by DEC-011 (the flag stays in tern-db)

With Settings › Shell set to WSL, db 0.2.3 typed the right line into the right shell and `tern-db.exe` still refused:
"tern-db add and connections draw through the Tern Surface Protocol: run them in a Tern pane." A Windows program started
from WSL through interop gets pipes, not a console. The SDK's `Session::connect` needs one (`GetConsoleMode` on stdin and
stdout), and even with one, a console host in between can answer the DA1 probe before Tern answers `hello`.

**Investigated first: launch without a shell.** `tern new tab|split [--cwd DIR] [--keep-open] -- COMMAND…` takes an argv, but
in a headless daemon with Settings › Shell set to fish the process tree was `tern daemon → fish -c /usr/bin/sleep 777 →
sleep`: the argv is joined and run through the user's shell, so under WSL it is `wsl.exe` → bash `-c` and the same interop
pipes. The plugin API has no argv launch either (`Launch` is `cwd`, a shell `command` string, and a plugin block). There is
no shell-free path, so the Windows program itself has to cope.

**Decision (tern-db 0.1.3, db 0.2.5):** `tern-db --tsp-stdio` (or `TERN_DB_TSP_STDIO=1`) runs the SDK's session over a
`Terminal` on stdin/stdout (`Session::with_terminal`): a reader thread gives the SDK a timed read, the DA1 probe is not
sent and a DA1 answer is dropped (Tern's `hello` reply is the only handshake, five seconds), nothing is restored on exit,
the size comes from TSP resize events, and `tern-db add` hands over to `tern-db open` with the flag kept. With no reply it
exits 2 with a message of its own. For a WSL pane (Windows + wsl flavor) the plugin types
`stty raw -echo; '/mnt/c/…/tern-db.exe' --tsp-stdio add; s=$?; stty sane; …` (fish: without the status) and refuses a
tern-db older than 0.1.3 with "Update tern-db (WSL needs 0.1.3+)". Other targets are unchanged. Windows authentication
(SSPI) keeps working because the Windows build runs.

**Rejected:**
* **Swapping Settings › Shell for one tab** (set the setting to PowerShell, open the tab, set it back): it rewrites the
  user's `settings.json` twice, races other windows, and overrides a deliberate WSL choice.
* **The Linux build inside WSL:** no SSPI, a separate configuration, and WSL's networking in front of VPN and SQL Server. (Reversed by DEC-011 once this option was shown dead.)

**Consequences:** The relay is untested on a real WSL: headless on Linux it was exercised with `cat | tern-db --tsp-stdio | cat`
in a Tern pane (pipes on both sides of the program, the pty raw), where the form drew, took keys and re-laid itself out when
the pane was split. What WSL's interop does to bytes, how Ctrl-C reaches a raw pty, and whether `wsl.exe` inserts its own
console host that answers DA1 are for the laptop. A plugin cannot see tern-db's "run them in a Tern pane" message, so the
README says what it means.

## DEC-011 - In WSL tabs the Linux tern-db runs inside WSL

**Date:** 2026-12-11
**Status:** Decided

DEC-010 made `tern-db.exe --tsp-stdio` speak TSP over pipes, and the db plugin typed `stty raw -echo; … --tsp-stdio …` for WSL
panes. On Thomas's work laptop (a WSL tab) three probes showed that it cannot work, whatever tern-db does:

| Probe, run from a WSL tab | Result |
|---|---|
| A Linux process prints the TSP `hello` APC | Tern answers with the OSC 877 reply: Tern speaks TSP fine in a WSL pane |
| `powershell.exe` prints the same APC | nothing arrives |
| `powershell.exe … \| cat` prints it | nothing arrives |

No output of a Windows executable reaches Tern intact from WSL, piped or not (the interop layer and its console host
interpret or drop the escape sequences). Nothing tern-db could do on the Windows side helps.

**Decision (db 0.2.6, tern-db 0.1.4):** when a new tab's shell is WSL, the plugin runs the **Linux build of tern-db inside
WSL** and types the plain posix line, with no `--tsp-stdio` and no `stty`. Details:

* *Deciding.* Before any pane exists: Settings › Shell naming WSL (`wsl.exe`, a path to it, `bash.exe` in System32); with the
  setting empty, the focused pane (as detected: program, `/mnt/c` or `\\wsl.localhost` directory). `-d NAME` /
  `--distribution NAME` in the setting selects the distro. When the tab that results is not what was decided (setting empty,
  focused pane WSL, default shell something else, or the reverse) the line is not typed and a toast says what to set.
* *Installing.* The Linux musl archive is fetched by the existing code (curl, SHA256SUMS), unpacked with `tar.exe`, then copied
  into WSL's ext4 home with `wsl.exe -e sh -c 'mkdir -p … && cp "$1" …tern-db.new && chmod +x … && mv -f …'` (argv, the
  Windows path as `/mnt/c/…` in `$1`: no string splicing, and a running binary is replaced, not overwritten) at
  `~/.local/share/tern-db/bin/tern-db`; the version comes from `wsl.exe -e … --version`. `tern-db` on WSL's PATH is looked up
  first. A drvfs (`/mnt/c`) copy was rejected: slow, and execute bits depend on mount options.
* *Running.* `list --json` and the updates go through `wsl.exe -e sh -c 'exec "$HOME/…/tern-db" "$@"' sh ARGS…`; the tab is a
  typed line, `"$HOME"'/.local/share/tern-db/bin/tern-db' --config '/mnt/c/Users/…/tern-db/connections.toml' open 'NAME'`.
* *One connections list.* `--config` is `%APPDATA%\tern-db\connections.toml` as WSL spells it, the file native Windows
  tern-db uses (DEC-035 of tern-db); the folder is made when missing. Consoles, history and window state stay in WSL's XDG
  folders: they are not shared with the Windows build.
* *Keyring.* WSL usually has no Secret Service. zbus falls back to `/run/user/<uid>/bus`; when neither
  `DBUS_SESSION_BUS_ADDRESS` nor that socket exists, tern-db 0.1.4 does not consult the keyring (no "keyring unavailable"
  note), tells the password prompt so, and hides "Remember in keyring". A bus without a Secret Service still fails at use, as
  before, with the note and a notice. `~/.pgpass` is unaffected.
* *Auth.* SQL logins, PostgreSQL passwords and Entra (`az login` inside WSL) work. Windows (domain) sign-in is the Windows
  build's SSPI and does not exist in the Linux one; PowerShell tabs keep using `tern-db.exe`.

**Rejected:** keeping `--tsp-stdio` in the plugin (dead by the probes; the flag stays in tern-db, harmless, and the plugin no
longer has `shell.raw_tty`); the Linux build as an extra step the user installs by hand (the plugin does it, as it does for
Windows).

**Consequences:** two copies of tern-db can be installed by one plugin (Windows and WSL), updated per mode, and the daily
check speaks of the copy the current mode uses. What only a WSL laptop shows: `wsl.exe -e sh -c` argument quoting (Windows
argv through `wsl.exe` to `sh`), the speed of the first `wsl.exe` start (timeouts are 30 s), and `tar.exe` on the archive.

## DEC-012 - run: find Godot outside Tern's PATH by fixed locations, by absolute path

**Date:** 2026-12-14
**Status:** Decided

**Decision (run 0.1.4):** when the Godot detector finds nothing on Tern's `PATH` and no
`../godot/Godot_v*_linux.x86_64` beside the project, it probes fixed places: `~/.local/bin`, `~/bin`,
`/opt/homebrew/bin`, `/usr/local/bin` and `/snap/bin` for `godot4`, `godot` and `godot-mono`, then
`Godot_mono.app` / `Godot.app` in `/Applications` and `~/Applications` (mono first for a C# project). A hit is
suggested by its absolute path. The two older lookups run first and return exactly what they did.

**Why:** Tern launched from the macOS Dock or Finder inherits launchd's `PATH`
(`/usr/bin:/bin:/usr/sbin:/sbin`), so `tern.getenv("PATH")` never holds the `~/.local/bin` the user's shell has,
and the sibling lookup only knows Linux downloads. On the MacBook every Godot project said "godot not found" while
Rider, which loads the login shell's environment, ran it. The suggestion's program is absolute because the run pane's
shell may not have the directory either, and `program` is single-quoted, so neither a bare name nor `~` is safe.

**Alternatives considered:** Asking the login shell for its `PATH` (`$SHELL -lc 'echo $PATH'`) - rejected;
`detect.luau` is synchronous and spawns nothing, it runs when a picker opens, and a login shell is slow and can print.
Telling the user to start Tern from a terminal or `launchctl setenv PATH` - rejected; a fix outside the plugin that is
lost at logout or needs `sudo` and a reboot to persist. Probing before the app `PATH` - rejected; it would change what
Linux, where `PATH` already works, suggests.

**Consequences:** A saved configuration made from a fallback hit holds a machine-specific absolute path, which is
fine because `.tern/run.json` is per-user and ignored. A Godot installed anywhere else still needs a saved
configuration. Windows is unchanged.

## DEC-013 - db: "Open Databases" focuses the open window; add and manage float over the focused pane

**Date:** 2026-12-14
**Status:** Decided

The palette command `window` (id kept) is now **Open Databases**. It opens `tern-db open` in a tab named Databases, unless this
session already has a busy tab of that name, which it focuses instead (`cx.session:tabs()`, then `cx.layout:focus`). **Add database
connection…** and **Manage database connections** (and the picker's last two rows) float a pane over the focused one and run
`tern-db add --popup` / `connections --popup` there; the line ends with the shell's own `exit`, so the pane closes when tern-db does. tern-db before 0.1.7 does not know
`--popup`, so the plugin leaves it out for those (the form then offers Open now, and the pane stays until closed). See tern-db DEC-046
and DEC-047. db 0.2.7 needs no new tern-db to work, only for the popups to close cleanly.

## DEC-014 - db: in WSL the plugin also installs the Windows tern-db.exe, as the password helper

**Date:** 2026-12-14
**Status:** Decided

WSL has no Secret Service, so the WSL tern-db remembers passwords by running the Windows `tern-db.exe secret …` (tern-db DEC-049).
In WSL mode the plugin therefore installs the Windows build too: the same release asset and the same plugin-data folder native
Windows uses (so a Windows tab and a WSL tab share one copy), before the first launch that needs it, without asking (the WSL
copy was already agreed to). It passes the path as `TERN_DB_WINDOWS_HELPER=/mnt/c/…` in the line typed into the WSL shell (an
environment prefix from `shell.line`'s `env`, translated like the connections file), and leaves it out when `tern-db.exe` is
already on WSL's PATH. "Update tern-db" updates the WSL copy and then, once that download is done, the Windows copy; the daily
check speaks of the older of the two. A failed helper download only means passwords are not remembered; the window still opens.
db 0.2.8 needs tern-db 0.1.9 for the passwords to be kept.

## DEC-015 - db: "Open SQLite file…" opens one file without saving a connection

**Date:** 2026-12-20
**Status:** Decided (issue #1)

tern-db 0.1.10 can open a SQLite database (tern-db DEC-050). A connection of `kind = "sqlite"` is listed by **Open database…** like any
other (its row shows `SQLite · <path> · read-only`). **Open SQLite file…** is for the file you only want to look at: it asks for a path in
the palette's prompt and runs `tern-db open-file '<path>'` in a tab named after the file, read-only, with nothing written to
`connections.toml`; a file worth keeping goes in through **Add database connection…**. The path is passed quoted, and tern-db expands a
leading `~/` itself, because a quoted `~` is not the shell's. A tern-db older than 0.1.10 is told so and not started, since it would
fail with "unrecognized subcommand". There is no file chooser: Tern's plugin surface offers none, so the prompt takes a typed or pasted
path (a WSL tab takes a Linux path, as every other command there does).
