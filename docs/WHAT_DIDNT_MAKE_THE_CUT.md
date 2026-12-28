# What didn’t make the cut

> Some of this I left out on purpose. Some of it I must’ve fucking forgot.

This page says what has been checked against the code, and what hasn’t. The source is roughly 38,000 lines without tests, and **not all of it has been read line by line**.

## Read for this pass

| File | Documented | Left out, and why |
| --- | --- | --- |
| `main.rs` | Commands, options, shortcuts, prompts, install and self-update flows | Exact progress and message text; test hooks are only in [Contributing](../CONTRIBUTING.md) |
| `diagnostics_cmd.rs` | `doctor`, `audit`, `repair`, `cache`, `clean`, `logs`, `sysinfo`, `rollback`, `upgrade` | The logo and color bar in `sysinfo`, because just run it |
| `ecosystem_cmd.rs` | `github` and `repo` commands | Layout of search results, scores and badges |
| `platform.rs` | Personality detection | Nothing user-facing |
| `operations.rs` | Listed as inactive | Its aliases and Pacman-style flags (`-S`, `-R`, `-Ss`, `-Sy`, `-Su`, `-Syu`) do nothing from the command line |
| `opm-config/src/lib.rs` | [Configuration](CONFIGURATION.md) | Parser internals |

| `package_manager.rs` | GitHub installs, list, info, verify, remove, rollback behavior | Database and receipt internals, progress events |
| `unified_install.rs` | Local, repository and prebuilt installs | Shared transaction internals |
| `repository.rs` | Priority, version choice, caching, unused index fields | Fetch error text, index updating used by `release --index-file` internals |
| `download.rs` | HTTPS rules, time limit, overwrite behavior | Temporary file handling |
| `self_update.rs` | Asset naming, checksums, rollback, abort option | Version comparison and replacement internals |
| `providers/github.rs` | Tokens, publishing limits, latest release, analysis requests | Error classification and redaction internals; commit comparison, which no command exposes |

Test code was skipped in every file.

## Not yet read line by line

These were searched or partly read, so the docs may still miss details.

- Interfaces: `tui.rs`, `ide_tui.rs`, `terminal.rs`, `startup.rs`, `audio.rs`, `icons.rs`
- Packages: `package_archive.rs`, `dependency.rs`, `receipts.rs`, `installed.rs`, `lifecycle.rs`, `changelog.rs`
- Network and updates: `download_history.rs`, `runtime_assets.rs`, `audio_assets.rs`
- Analysis and system: `repo_analysis.rs`, `github_search.rs`, `audit.rs`, `sys_pm.rs`, `diagnostics.rs`, `sysinfo.rs`, `platform_env.rs`, `error.rs`, `personality.rs`, `paths.rs`, `lib.rs`
- IDE services: everything in `ide/`
