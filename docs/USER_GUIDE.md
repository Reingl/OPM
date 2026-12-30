# User guide

> The boring-but-useful page. Read the bit about `remove`, because it does not ask “are you sure?”. It just fucking does it.

OPM packages and native system packages are separate. This page covers OPM packages. See [System packages](SYSTEM_PACKAGES.md) for `opm sys`.

## Discover

```sh
opm github search "rust terminal tool" --has-releases --limit 5
opm github refine "in rust with releases for android limit:5"
opm github info OWNER/REPOSITORY
opm analyze OWNER/REPOSITORY
```

`analyze` reports installability, maintenance and security signals. It is an assessment, not a guarantee. One analysis makes several GitHub requests. If you hit the rate limit, the remaining checks are reported as unavailable, not as passed. Set `OPM_GITHUB_TOKEN` if GitHub rate limits you.

## Install

| Source | Command |
| --- | --- |
| OPM package on GitHub | `opm install OWNER/REPOSITORY` |
| Ordinary release archive | `opm install OWNER/REPOSITORY --prebuilt` |
| Configured repository | `opm install PACKAGE` |
| Local archive | `opm install FILE.tar.gz --local` |

For a local archive that has no `opm.toml` inside, add `--manifest opm.toml`. Add `--sha256 HASH` to check it against a known checksum.

`--prebuilt` takes one `.tar.gz` or `.tgz` asset naming your OS and architecture. If there is none, it takes a single bare program such as `tool-linux-arm64` and installs it as `bin/REPOSITORY`. Either needs a SHA-256 checksum, from a file or from GitHub’s digest. A Linux build is not used on Android. `--analyze` runs the analysis first and stops if the repository is blocked or has no native OPM release.

![How an install works](../assets/documentation/diagrams/install.svg)

If `opm install OWNER/REPOSITORY` finds no OPM release or a bad manifest, OPM goes on to analyze the repository and tells you what it found. It still reports the install as failed.

## Build from source

```sh
opm install OWNER/REPOSITORY --build
```

OPM offers this when there is no release, or none for your device. A source build is not guaranteed to work. You need “Allow source build” turned on, plus `git` and the language tools.

| Status | Meaning |
| --- | --- |
| NO COMPATIBLE PREBUILT BINARY | The latest release has nothing for your platform |
| SOURCE BUILD SUPPORTED | OPM recognised a Rust, Go, Python or Node.js program |
| SOURCE BUILD UNSUPPORTED | Another kind of project, a library, or several programs |
| BUILD FAILED | A tool is missing or the build itself failed |

> **Warning:** building runs the project’s own scripts with your permissions. Only build code you trust.

It builds the latest commit of the default branch, not the latest release. Not every project compiles or runs on Android. Python and Node.js tools still need their runtime installed afterwards, and updating your Python version may mean rebuilding.

## How installing behaves

- OPM never overwrites a file it did not install for that package. If any target file exists, the install stops.
- `--upgrade` only moves to a newer version. The same or an older version is refused.
- Upgrading replaces the package’s files, including ones you edited. Files the new version no longer ships are removed. If the upgrade fails, OPM tries to restore the old files.
- `--prebuilt` names the package after the repository and unpacks the archive as it is. A top folder such as `tool-1.0/` stays, so the program may not land in `bin/`. Dots in a repository name become dashes.
- OPM refuses to use `/` or the Termux prefix as the install root, and a root that is a symbolic link.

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

> **Warning:** OPM asks first only when other packages depend on the one you are removing (`-y` skips that). Otherwise removal is immediate. Your edits to its files are deleted too.

Packages pulled in as dependencies are marked as automatic, and `opm remove` lists the ones no longer needed. Installs made before this change stay marked as manual.

If removal hits a symbolic link or something that is not a regular file, it stops partway. Run `opm verify PACKAGE` before removing anything you have changed.

## Download a file only

```sh
opm download URL DESTINATION --sha256 HASH
```

Download rules, which also apply to installs:

- HTTPS on port 443 only, with no username or password in the URL, and at most five redirects.
- `opm download` will not overwrite an existing file.
- A download must finish within five minutes and cannot be resumed.
- GitHub release files are fetched without your token, so installing from private repositories is not supported.
- `opm install OWNER/REPOSITORY` sees only the latest full release, never a prerelease.

## Use a different root

`--root DIRECTORY` works on the package commands. Use the same root every time, or set `install.default_root` in the [configuration](CONFIGURATION.md).

`opm download` also keeps a local history (`download-history.sqlite3` in the data directory) and comments on how your speed compares with last time.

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

`opm repair` applies the steps marked `[SAFE]` right away; only `[DESTRUCTIVE]` steps wait for a yes. `doctor`, `audit` and `verify` exit with an error when they find problems, so scripts can rely on them. Prompts for `repair`, `clean` and `upgrade` default to no.

`-y` skips the prompt on `repair`, `clean` and `upgrade`. Read the plan without it first.
