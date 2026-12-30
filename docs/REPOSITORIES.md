# Repositories

> No repository comes preconfigured. If search finds nothing, that’s probably why, not some cursed bullshit.

A repository is an `opm-index.toml` file served over HTTPS that lists packages, versions and artifacts. None is configured by default.

## Use one

```sh
opm repo add NAME https://example.invalid/opm-index.toml
opm repo sync NAME
opm repo search QUERY
opm install PACKAGE
opm repo verify NAME
opm repo remove NAME
```

The URL above is a placeholder. Only add sources you trust: a checksum in an index proves the file matches the index, not that the publisher is honest.

`repo sync` only syncs enabled sources. `repo verify` checks the cached copy, so sync first. `repo remove` also deletes the cache. Search results say whether there is a build for your machine.

`repo add` rewrites the configuration file. Cached indexes are considered fresh for 24 hours by default.

The same source written by hand:

```toml
[[repositories.sources]]
name = "example"
url = "https://example.invalid/opm-index.toml"
kind = "custom"
priority = 50
enabled = true
mirrors = []
```

## Which package wins

- The **higher** `priority` number is checked first. Ties go by name.
- The first repository with a compatible version wins, even if a lower-priority one has a newer version.
- Within it, the newest version that is not yanked and has an artifact for your machine is chosen. You cannot ask for a specific version from the command line.
- Installs and upgrades use a stale cache without complaint, so run `opm repo sync`.

> **Warning:** a dependency chain is not one transaction. If a later package fails, dependencies already installed stay. Upgrades also do not upgrade an installed dependency; a newer requirement reports a conflict.

## Build an index automatically

Put each manifest in `recipes/NAME/opm.toml` and each archive from `opm publish --build` in `dist/`. Then, from the repository folder:

```sh
python3 tools/make-index.py OWNER/REPOSITORY
```

It writes `opm-index.toml` with the hashes and sizes filled in. Add `--upload` to create the releases and upload the archives with `gh`. Upload each archive to a release tagged `NAME-vVERSION`, then commit the index.

## Write an index by hand

```toml
format_version = 1

[repository]
name = "example"
provider = "github"
url = "https://github.com/OWNER/REPOSITORY"
ttl_seconds = 86400

[[packages]]
name = "hello"
description = "Example package"
license = "MIT"

[[packages.versions]]
version = "1.0.0"

[packages.versions.runtime_dependencies]

[[packages.versions.artifacts]]
os = "linux"
arch = "x86_64"
filename = "hello-1.0.0-linux-x86_64.tar.gz"
url = "https://github.com/OWNER/REPOSITORY/releases/download/hello-v1.0.0/hello-1.0.0-linux-x86_64.tar.gz"
sha256 = "REPLACE_WITH_64_CHARACTER_HASH"
size = 1234
```

List versions newest first: `repo search` shows the first one that is not yanked.

Replace the capitals, hash and size with real values. All URLs must use HTTPS, sizes must be above zero, and the index is limited to 8 MiB.

Versions may also set `yanked`, `published_at`, `optional_dependencies`, `build_dependencies`, `required_assets`, `manifest_url` and `manifest_sha256`. Artifacts may set `mirrors` and `compatible_opm`.

`manifest_url`, `manifest_sha256`, `required_assets` and `homepage` are not used during installs, `size` is not compared with the download, and `kind` is only a label. The SHA-256 is what gets checked.

Installing from a repository also resolves runtime dependencies found in the configured indexes.
