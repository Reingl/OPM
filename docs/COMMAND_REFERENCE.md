# Command reference

> Every command, no life story. You’re welcome, damn it.

Global options: `--config FILE`, `--no-audio`, `--reduced-motion`. Use `opm COMMAND --help` for built-in help.

Plain `opm` prints the banner and your detected personality.

## Packages

| Command | Options |
| --- | --- |
| `install TARGET` | `--root DIR`, `--upgrade`, `--analyze`, `--local`, `--manifest FILE`, `--sha256 HASH`, `--prebuilt`, `--from-repo` |
| `list` | `--root DIR` |
| `info NAME` | `--root DIR` |
| `verify NAME` | `--root DIR` |
| `remove NAME` | `--root DIR`, `-y/--yes` |
| `upgrade` | `--root DIR`, `--check`, `-y/--yes` |
| `download URL DESTINATION` | `--sha256 HASH` (required) |
| `analyze REPOSITORY` | |

## Discovery and repositories

| Command | Options |
| --- | --- |
| `github search QUERY` | `--language`, `--topic`, `--category`, `--has-releases`, `--include-archived`, `--limit N` (default 10, maximum 30) |
| `github info REPOSITORY` | |
| `github refine TEXT` | |
| `repo list` | |
| `repo add NAME URL` | `--priority N` (default 50), `--kind` (default `custom`), `--mirror URL` |
| `repo remove NAME` | |
| `repo sync [NAME]` | |
| `repo search QUERY` | |
| `repo verify [NAME]` | |

## Maintenance

| Command | Options |
| --- | --- |
| `doctor`, `audit`, `cache` | `--root DIR` |
| `repair`, `clean` | `--root DIR`, `-y/--yes` |
| `logs` | `--limit N` (default 10), `--latest` |
| `sysinfo` (alias `fetch`) | `--root DIR` |
| `target` | |
| `config-check` | |
| `self-update` | `--check`, `--changelog`, `-y/--yes`, `--source DIR` |
| `rollback` | lists backups; does not restore |

## System, TUI and IDE

| Command | Details |
| --- | --- |
| `sys [search\|info\|install\|remove\|update\|upgrade\|list\|clean]` | [System packages](SYSTEM_PACKAGES.md) |
| `tui [--root DIR]` | [TUI guide](TUI_GUIDE.md) |
| `ide [open\|check\|templates\|new\|search\|symbols\|recent\|recovery]` | [IDE guide](IDE_GUIDE.md) |

## Developer

| Command | Options |
| --- | --- |
| `validate MANIFEST` | |
| `myrepo init`, `bind`, `add`, `publish`, `status` | [Your own repository](MY_REPOSITORY.md) |
| `plugin add`, `list`, `remove`; `x NAME` | [Plugins](PLUGINS.md) |
| `report [PACKAGE]` | [Compatibility reports](REPORTS.md) |
| `auth login`, `auth encrypt`, `auth status`, `auth logout` | GitHub sign-in for publishing |
| `publish` | `--check` or `--build`; `--manifest`, `--changelog`, `--output-dir`, `--repository OWNER/REPO`, `--draft`, `--prerelease` |
| `release` | `--check` or `--build`; `--changelog`, `--output-dir`, `--repository`, `--draft`, `--prerelease`, `--index-file` |

Shortcuts: `opm -Pc` is `publish --check`, `opm -Pb` is `publish --build`, and `opm -Pbr OWNER/REPO` also publishes (`-Pbr=OWNER/REPO` works too).

`github refine` needs an earlier `github search`; OPM saves that search in its data directory.
