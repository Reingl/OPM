# Terminal UI

> Menus, themes, sounds and a startup intro. Is it necessary? Hell no. Press Enter to skip it, you impatient bastard.

```sh
opm tui
opm tui --root DIRECTORY
opm --no-audio --reduced-motion tui
```

It needs an interactive terminal and `[tui] enabled = true` (the default).

A startup intro plays first. Press Enter or Esc to skip it.

## Screens

| Screen | Use |
| --- | --- |
| Packages | Installed and repository packages: install, verify, remove |
| Repositories | Add, sync, verify and remove sources |
| Explore GitHub | Search, inspect and install |
| System | The `opm sys` operations |
| Diagnostics | Doctor, audit, clean, repair, system information, backups |
| Settings | Audio, intro, motion, theme and backend preferences |
| Self-Update | Check and install OPM updates |
| GitHub Sign-in | Sign in, encrypt, check or delete the token |
| Build & Publish | Check, package or upload a project |
| IDE Studio | Opens the [IDE](IDE_GUIDE.md) in the current directory |
| Help | Keys and color meanings |

## Keys everywhere

| Key | Action |
| --- | --- |
| Up/Down or `j`/`k` | Move or scroll |
| `1`–`9` | Jump to a dashboard entry |
| Enter | Open or run |
| Esc or `b` | Back |
| `?` | Help |
| `q` | Back to the dashboard; exits from the dashboard |
| Mouse wheel and click | Scroll and select, when mouse support is on |

## Screen keys

| Screen | Keys |
| --- | --- |
| Packages | Tab tabs, `/` filter, `i` install, `v` verify, `d` remove, `r` refresh |
| Repositories | `a` add (`name\|URL`), `s` sync, `v` verify, `d` remove |
| Explore | `/` search, `f` refine, `o` open a repository, `1`–`4` detail tabs, `i` install |
| Diagnostics | `a` audit, `c` clean, `r` repair, `i` system info, `b` backups, `f` refresh |
| Settings | Space, `h` or `l` change; `s` save |
| Self-Update | `r` check, `u` install |

Saving settings rewrites your configuration file, so keep a copy if it has comments you value.

## Appearance and sound

Themes are `console`, `ps1`, `ps2`, `ps3`, `ps4`, `abyss`, `phosphor`, `minimal` and `mono`. Progress styles are `bar`, `blocks` and `compact`. The startup intro, its animation and sound can each be turned off. See [Configuration](CONFIGURATION.md).

Screenshots are not included yet. Only real captures of OPM belong in `assets/documentation/tui/`.
