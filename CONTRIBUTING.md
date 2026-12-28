# Contributing

> Pull requests welcome. Run the damn tests first.

Open an [issue](https://github.com/Reingl/OPM/issues) before large changes.

## Layout

| Path | Contents |
| --- | --- |
| `crates/opm-cli` | Commands, TUI, IDE interface, audio |
| `crates/opm-core` | Packages, repositories, providers, updates, IDE services |
| `crates/opm-config` | Configuration schema |
| `changelogs/` | Earlier release notes |

## Visual and audio test hooks

Set `OPM_TEST_AUDIO=all`, or one of `OPM_TEST_CRITICAL_SCREEN=1`, `OPM_TEST_RECOVERY_SCREEN=1`, `OPM_TEST_RECOVERY_PROGRESS_SCREEN=1` or `OPM_TEST_SECURITY_WARNING=1`, then run `opm` to preview that sound or screen.

## Before a pull request

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets
cargo test --workspace
```

Keep changes focused, add tests for behavior changes, and update the matching page in [docs](docs/README.md). Never commit tokens. Contributions are under the [MIT License](LICENSE).
