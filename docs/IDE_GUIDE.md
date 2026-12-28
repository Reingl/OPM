# IDE

```sh
opm ide                                  # current directory
opm ide open DIRECTORY --theme abyss --panel git
```

It needs an interactive terminal. Themes: `ps-console`, `abyss`, `phosphor`, `midnight`, `mono`. Panels: `explorer`, `editor`, `terminal`, `build`, `git`, `search`, `symbols`, `tools`.

## Getting around

Keys `1`–`8` select Files, Edit, Term, Build, Git, Find, Syms and Tools. Tab moves to the next panel. `T` changes theme. `q` or Ctrl+C quits, outside insert mode. With unsaved work, OPM asks first and saves a recovery snapshot.

## Editor

The editor is modal. Press `i` to type and Esc to return to normal mode.

| Mode | Keys |
| --- | --- |
| Normal | `s` save, `u` undo, `y` redo, `/` find, `R` replace, `[` `]` tabs, `t` scratch tab, `v` split, `x` close, `b` build, `c` check |
| Insert | Ctrl+S save, Ctrl+Z undo, Ctrl+Y redo |

The status line and settings list mention Ctrl+P, Ctrl+Q and F-keys. These are not wired up in 0.2.0, and `[ide.keybindings]` does not remap anything.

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

Build tools exist for Rust, Python, Node.js, C/C++, Go and shell projects. The matching toolchain must be installed.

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

> **Warning:** tasks and plugins run programs. Read this file before running them in a project you did not write.

Real screenshots can go in `assets/documentation/ide/`.
