# IDE

> A whole damn IDE inside a package manager. Press `i` to type, or sit there wondering why the fucking thing ignores you.

```sh
opm ide                                  # current directory
opm ide open DIRECTORY --theme abyss --panel git
```

It needs an interactive terminal. Themes: `ps-console`, `abyss`, `phosphor`, `midnight`, `mono`. Panels: `explorer`, `editor`, `terminal`, `build`, `git`, `search`, `symbols`, `tools`.

## Getting around

Keys `1`–`8` select Files, Edit, Term, Build, Git, Find, Syms and Tools. Tab moves to the next panel. `T` changes theme. `q` or Ctrl+C quits, outside insert mode. With unsaved work, OPM asks first and saves a recovery snapshot.

## Nano-style keys and settings

| Key | Action |
| --- | --- |
| Ctrl+O | Save |
| Ctrl+X | Close tab (asks if unsaved) |
| Ctrl+W | Find |
| Ctrl+K / Ctrl+U | Cut lines / paste them |
| Ctrl+G | Key reminder |
| Ctrl+P or `,` | Settings (`,` outside insert mode) |

Press `9` or tap **Set** for settings. You can also tap panel and file tabs.

Settings are saved in OPM’s data directory, not your `config.toml`. A project’s own theme still wins. See [Plugins](PLUGINS.md).

## Editor

The editor is modal. Press `i` to type and Esc to return to normal mode.

| Mode | Keys |
| --- | --- |
| Normal | `s` save, `u` undo, `y` redo, `/` find, `R` replace, `[` `]` tabs, `t` scratch tab, `v` split, `x` close, `b` build, `c` check |
| Insert | Ctrl+S save, Ctrl+Z undo, Ctrl+Y redo |

Ctrl+Q quits from any mode. The settings list also mentions F-keys, which are not wired up, and `[ide.keybindings]` does not remap anything.

## Panels

| Panel | Keys |
| --- | --- |
| Files | Enter open, `h` up, `a` file, `A` folder, `r` rename, `m` move, `d` delete, `.` hidden files, `n` new project, `R` refresh |
| Term | Enter run a command, `n` new session, `]` next, `k` stop, `x` close |
| Build | `b` build, `c` check, `r` run, `t` test, `l` lint, `f` format check |
| Git | `s` stage, `u` unstage, `c` commit, `f` fetch, `p` pull, `P` push (confirmed), `R` refresh |
| Find | `/` search, Enter jump |
| Syms | `R` reindex, Enter jump |
| Tools | Left/Right tabs, Enter run a task or plugin, `R` refresh |

While a build action runs, the bottom lines show the time and latest output. Press Esc to stop it; some compiler processes may take a moment to exit. Custom tasks work the same way. Git actions still block until they finish.

Build tools exist for Rust, Python, Node.js, C/C++, Go and shell projects. The matching toolchain must be installed.

The terminal panel runs commands with `$SHELL` (or `/bin/sh`) and understands `cd`. It keeps 500 lines of output and 100 history entries. The editor keeps 128 undo steps per file. Project search skips files over 1 MiB and stops at 250 results. The Git panel needs `git` installed.

## Commands without the interface

```sh
opm ide check
opm ide templates
opm ide new rust-cli hello
opm ide search "TODO" . --case-sensitive
opm ide symbols . --filter main
opm ide recent
opm ide recovery
```

Templates: `rust-cli`, `rust-lib`, `opm-package`, `python-cli`, `c-hello`, `shell-script`, `node-cli`.

## Workspace settings

Put `.opm-ide.toml` in the project:

```toml
theme = "abyss"
tab_width = 2
insert_spaces = true
ignored_dirs = ["vendor"]

[[tasks]]
name = "test"
command = "cargo"
args = ["test"]

[[plugins]]
name = "count"
executable = "wc"
args = ["-l", "Cargo.toml"]
enabled = true
```

Plugins receive `OPM_IDE_WORKSPACE` and, when a file is open, `OPM_IDE_ACTIVE_FILE`.

> **Warning:** tasks and plugins run programs. Read this file before running them in a project you did not write.

Real screenshots can go in `assets/documentation/ide/`.
