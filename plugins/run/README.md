# run

A [Tern](https://stencil.so/tern) plugin, part of [tern-tools](../../README.md): JetBrains-style run
configurations for a project.

The window
half adds a "Run" group to the command palette (only in a directory that is a
project), a `▶ <name>` segment to the widget bar's Plugin segments, and runs a
configuration in a shell pane: the first run splits one below the pane you were
in, with focus left where it was; later runs reuse it, interrupting a command
still running there first.

```bash
tern plugin install github.com/ThomasLewis1028/tern-tools/plugins/run
# or, from a checkout: tern plugin link plugins/run
tern plugin list                  # run ... ready
```

| Command | Default chord | Does |
|---|---|---|
| Run selected configuration | Ctrl+Shift+F10 | runs the last selected one for this project (the picker when none) |
| Run configuration… | Alt+Shift+F10 | picker: Saved, then Detected, then Edit configurations… |
| Run with arguments… | - | pick one, edit its arguments, run once without saving them |
| Stop run | Alt+Shift+F2 | sends Ctrl+C to the selected configuration's pane |
| Edit run configurations | - | opens the `run.configs` block beside the pane |
| Edit run configurations file | - | opens `.tern/run.json`, creating an empty one |

Tern's own keymap already binds Shift+F10 and Ctrl+F2 (a plugin chord it
binds is left out, with a `plugin bind left out` warning). To get Rider's
chords anyway, put `"shift+f10": "plugin.run.run"` and
`"ctrl+f2": "plugin.run.stop"` in `settings.json` `keybinds`; user entries win.

A *project* is the nearest directory up from the pane's with a
`.tern/run.json`; else the git root, when a `*.csproj`, `*.sln`, `*.slnx`,
`project.godot`, `Cargo.toml`, Gradle file or `pom.xml` sits anywhere between
the pane and it; else, with no git root, the topmost such directory below
`$HOME`. Without a file the picker still offers what the project suggests:
Godot (`Player`, `Editor` with the newest `godot4`/`godot`/`godot-mono` on
`PATH` or `Godot_v*_linux.x86_64` in `../godot/`, and `dotnet build` of the
solution before Player), every runnable non-Godot, non-test csproj up to three
levels down (`dotnet run --project`), `cargo run` and each `src/bin`, Gradle
`run`/`bootRun`, Maven `exec:java`/`spring-boot:run`. Nothing is written until
you Add one in the editor.

`PATH` there is Tern's own, not your shell's: Tern started from the macOS Dock or
Finder has launchd's `/usr/bin:/bin:/usr/sbin:/sbin`. When neither lookup finds
Godot, the plugin tries `~/.local/bin`, `~/bin`, `/opt/homebrew/bin`,
`/usr/local/bin` and `/snap/bin` for the same names, then `Godot_mono.app` and
`Godot.app` in `/Applications` and `~/Applications` (the mono bundle first for
a C# project), and suggests what it finds by its absolute path. Only when all of
that fails is the suggestion marked "godot not found". See DEC-012.

`<root>/.tern/run.json`:

```json
{
  "version": 1,
  "configurations": [
    {
      "name": "Player",
      "program": "../godot/Godot_v4.7.2-stable_mono_linux.x86_64",
      "args": "--path .",
      "cwd": ".",
      "env": { "GODOT_VERBOSE": "1" },
      "before": "dotnet build AbCaelestis.sln"
    }
  ]
}
```

`name` (unique) and `program` are required. `args` and `before` are shell
text, passed as written (quotes and `$VARS` work); `program`, `cwd` and the
`env` values are literal. `cwd` is relative to the project root (absolute and
`~/` work; default the root), and `program` and `args` start there. `before`
runs first and the program starts only if it succeeds. `${root}` is the
project root in all of them. A bad file names the field
(`configurations[2].program: required`) in a toast and in the editor, and the
editor won't save over it. The plugin writes the file with two-space indent,
that key order, empty optional fields left out and a trailing newline, so
diffs stay small. The line a run types is
`cd '<cwd>' && clear && <before> && K='v' 'program' args`: environment as an
assignment prefix, not `env`, so shell functions still apply.

The editor block (`run.configs`) has the saved configurations and detected
ones on the left (Add saves one) and a form on the right: Run, Save,
Duplicate, Revert, Delete, Edit as file. Edits are kept per row until you Save
and survive a plugin reload. The file is re-read when it changes on disk, and
the editor says so if the selected one was removed. Run in the editor goes
through a `tern-run://run?root=…&name=…` link that the window half answers.

Selected configuration and pane ids are per-machine state in the plugin's
data directory (`tern.kv`), never in the repo file. Limits: the window half
reads the local disk, so panes on a remote host aren't projects; only Linux
shells with Tern's integration are tested.

## Which shell

The line a run types (`cd`, `clear`, your `before`, the environment, the program) is written for the shell the run pane
really runs: Settings › General › Shell, and when that is empty the pane's own program. bash, zsh, sh, dash and ksh get
exactly what they always got; fish (3.1+), PowerShell 7, Windows PowerShell 5.1, cmd.exe and nushell get their own syntax
(`&&` becomes `; if ($?) { … }` in Windows PowerShell; a PowerShell environment is set only for the program). On Windows,
Git Bash gets `C:/…` paths and WSL `/mnt/c/…`. `before` and `args` are your own text: write them for the shell you use.
The Edit block's preview line is always shown in POSIX syntax. See [DEC-008](../../docs/decision-log.md).

## Windows shells

The command is written for the shell the pane really runs, which is worked out when the shell is up (not when the tab is
made) from Settings › General › Shell, the pane's program and its working directory:

| Shell | How it is recognised | What is typed |
|---|---|---|
| **WSL** (`wsl.exe`, the distro's bash) | the setting or program is `wsl`/`wsl.exe`/`System32\bash.exe`, or the pane's directory is `\\wsl.localhost\…`, `\\wsl$\…`, `/mnt/c/…` or another POSIX path that is not a `/c/…` drive path | bash syntax; Windows paths become `/mnt/c/…` (Windows programs run through WSL interop) |
| **PowerShell 7 / Windows PowerShell 5.1** | program `pwsh`/`powershell` (with or without `.exe`, or a full path) | `& 'C:\…\tern-db.exe' add`, valid in both |
| **Git Bash / MSYS2 / Cygwin** | program `bash`, `sh`, `git-bash`, `mintty`… with a `C:\…` or `/c/…` directory | bash syntax with `C:/…` paths |
| **cmd.exe** | program `cmd` | `"C:\…\tern-db.exe" add` |

When Tern reports nothing it can be recognised by, the plugin writes a line every Windows shell reads (an unquoted
`C:/…/tern-db.exe add`) if the path has nothing to quote, otherwise Windows PowerShell syntax, and says so with a toast. In
either case, **Settings › General › Shell** overrides the detection (use `wsl.exe`, `pwsh.exe` or a path to Git's
`bash.exe`). **Show shell detection** in the palette toasts what it saw (program, setting, directory) and what it chose; send
that when a shell is mis-detected.

## Keeping `.tern/run.json` out of git

Run configurations are personal (your Godot path, your arguments), so ignore the
file rather than commit it. Once, for every repository on the machine:

```bash
echo '.tern/run.json' >> "$(git config --global core.excludesFile || echo ~/.config/git/ignore)"
```

or per repository, in its `.gitignore`.

## Update checks

Once a day at most (when Tern starts, or on the first command of the day) the plugin looks, quietly and in the
background, for a newer version of this plugin. It never installs anything by itself: a newer version is offered with a toast
(once per version), a clickable `⬆ …` segment in the status bar (place the **Plugin segments** widget with Edit widgets…)
and a palette command named for the version.

* **This plugin** is checked with `git ls-remote --tags` (git's own https protocol, not the GitHub REST API) for tags
  `run-v<x.y.z>`; pre-release tags are ignored. **Update Run plugin to X** runs
  `tern plugin install --force github.com/ThomasLewis1028/tern-tools/plugins/run` through the `tern` found in `TERN_EXE`, on
  `PATH` or in the usual install places; the plugin reloads and says "updated to X". That installs the repository's
  current default branch, which can be newer than the tag. It needs `git`.
* Only copies installed from git are checked (the ones with a `.tern-origin.json`, which Install… and `tern plugin install`
  write). A copy made with `tern plugin link`, or copied by hand, never checks and never offers anything.
* **Check for … updates now** ignores the daily limit and also says when everything is up to date.
  **Turn … update checks off / on** stops the daily check (the manual one still works). The setting and the last check time
  live in the plugin's data folder (`kv.json`).
