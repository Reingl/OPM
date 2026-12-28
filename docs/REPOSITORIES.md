# Repositories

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

## Publish an index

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

Replace the capitals, hash and size with real values. All URLs must use HTTPS, sizes must be above zero, and the index is limited to 8 MiB.

Versions may also set `yanked`, `published_at`, `optional_dependencies`, `build_dependencies`, `required_assets`, `manifest_url` and `manifest_sha256`. Artifacts may set `mirrors` and `compatible_opm`.

Installing from a repository also resolves runtime dependencies found in the configured indexes.
