# User guide

OPM packages and native system packages are separate. This page covers OPM packages. See [System packages](SYSTEM_PACKAGES.md) for `opm sys`.

## Discover

```sh
opm github search "rust terminal tool" --has-releases --limit 5
opm github refine "in rust with releases for android limit:5"
opm github info OWNER/REPOSITORY
opm analyze OWNER/REPOSITORY
```

`analyze` reports installability, maintenance and security signals. It is an assessment, not a guarantee. Set `OPM_GITHUB_TOKEN` if GitHub rate limits you.

## Install

| Source | Command |
| --- | --- |
| OPM package on GitHub | `opm install OWNER/REPOSITORY` |
| Ordinary release archive | `opm install OWNER/REPOSITORY --prebuilt` |
| Configured repository | `opm install PACKAGE` |
| Local archive | `opm install FILE.tar.gz --local` |

For a local archive that has no `opm.toml` inside, add `--manifest opm.toml`. Add `--sha256 HASH` to check it against a known checksum.

`--prebuilt` needs exactly one `.tar.gz` or `.tgz` asset naming your OS and architecture, plus a checksum. `--analyze` runs the analysis first and stops if the repository is blocked or has no native OPM release.

![How an install works](../assets/documentation/diagrams/install.svg)

To add binary sources, see [Repositories](REPOSITORIES.md).

## Inspect and verify

```sh
opm list
opm info PACKAGE     # source, checksum, files, dependencies
opm verify PACKAGE   # missing or modified files
opm audit            # verify everything
```

## Upgrade

```sh
opm upgrade --check                       # repository packages
opm upgrade
opm install OWNER/REPOSITORY --upgrade    # a GitHub package
```

`opm upgrade` compares against cached repository indexes, so run `opm repo sync` first. It does not update OPM itself; see [Self-update](SELF_UPDATE.md).

## Remove

```sh
opm info PACKAGE     # check “Required by” first
opm remove PACKAGE
```

> **Warning:** removal is immediate and does not stop you removing a package that others depend on.

## Download a file only

```sh
opm download URL DESTINATION --sha256 HASH
```

## Use a different root

`--root DIRECTORY` works on the package commands. Use the same root every time, or set `install.default_root` in the [configuration](CONFIGURATION.md).

## Diagnose and recover

| Command | Purpose |
| --- | --- |
| `opm doctor` | Check executable, platform, config, database, receipts, audio and cache |
| `opm repair` | Fix staging leftovers and receipt problems; asks before destructive steps |
| `opm cache` | Show state and cache usage |
| `opm clean` | Remove stale staging files after confirmation |
| `opm logs --latest` | Show the newest crash report, with credentials redacted |
| `opm sysinfo` | Host and OPM summary (alias `fetch`) |
| `opm rollback` | List preserved self-update backups and how to restore them |

`-y` skips the prompt on `repair`, `clean` and `upgrade`. Read the plan without it first.
