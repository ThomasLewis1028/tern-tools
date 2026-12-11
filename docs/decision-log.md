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

