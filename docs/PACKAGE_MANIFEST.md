# Package manifest (`opm.toml`)

> Uppercase letters in the package name? Rejected. Don’t take that shit personally.

```toml
format_version = 1

[package]
name = "hello"
version = "1.0.0"
description = "A small example"
license = "MIT"

[platform]
os = ["linux", "android"]
architecture = ["x86_64", "aarch64"]

[dependencies.runtime]
# other-package = ">=1.0, <2.0"

[publisher]
name = "Your Name"
url = "https://example.invalid"
```

| Field | Rule |
| --- | --- |
| `format_version` | Required, `1` |
| `package.name` | Required; lowercase letters, digits, `-`, `_` |
| `package.version` | Required semantic version |
| `package.description` | Optional |
| `package.license` | Optional, not blank |
| `platform.os` | `linux`, `android`, `windows`, `macos`; empty means any |
| `platform.architecture` | `x86_64`, `aarch64`; empty means any |
| `publisher.name` | Required if `[publisher]` is present |
| `lifecycle.status` | Parsed: `active`, `deprecated`, `eol`. Has no effect yet |
| `lifecycle.message` | Parsed. Not shown or required yet |

`windows` and `macos` pass validation, but OPM’s own supported targets are Linux and Android.

## Dependencies

Use `[dependencies.runtime]`, `[dependencies.build]` or `[dependencies.optional]`. Names must be OPM package names and values semantic version requirements. Entries directly under `[dependencies]` are treated as runtime dependencies.

Direct GitHub and local installs require runtime dependencies to be installed already. [Repository](REPOSITORIES.md) installs can resolve them.

Optional and build dependencies are recorded but not required for installation.

Check the file with `opm validate opm.toml`.
