# Contributing

Open an [issue](https://github.com/Reingl/OPM/issues) before large changes.

## Layout

| Path | Contents |
| --- | --- |
| `crates/opm-cli` | Commands, TUI, IDE interface, audio |
| `crates/opm-core` | Packages, repositories, providers, updates, IDE services |
| `crates/opm-config` | Configuration schema |
| `changelogs/` | Earlier release notes |

## Before a pull request

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets
cargo test --workspace
```

Keep changes focused, add tests for behavior changes, and update the matching page in [docs](docs/README.md). Never commit tokens. Contributions are under the [MIT License](LICENSE).
