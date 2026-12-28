![OPM, the Open Package Manager](assets/documentation/banner.png)

# OPM

> Welcome. It installs shit, checks the shit it installed, and then gives you an IDE because apparently I don’t know when to stop.

OPM is a Rust tool for distributing and managing software on Android (Termux) and Linux. It installs its own packages with SHA-256 records, drives your system’s package manager, and includes a terminal interface and an IDE.

[Install](docs/INSTALLATION.md) · [Quick start](docs/QUICKSTART.md) · [Documentation](docs/README.md) · [Releases](https://github.com/Reingl/OPM/releases)

![The parts of OPM](assets/documentation/diagrams/architecture.svg)

## What it does

- **Packages:** install from GitHub Releases, `opm-index.toml` repositories or local archives, then verify, upgrade and remove them.
- **System packages:** `opm sys` works with `pkg`, APT, Pacman, DNF, APK or a backend you define.
- **Terminal UI:** `opm tui` covers packages, repositories, GitHub search, diagnostics and settings.
- **IDE:** `opm ide` has an editor, file explorer, terminal, build tools, Git, search and symbols.
- **Publishing:** validate, archive, checksum and release your software.
- **Maintenance:** `doctor`, `audit`, `repair`, `clean`, `logs` and checked self-updates.

## Quick look

```sh
opm target                      # show the detected platform
opm install OWNER/REPOSITORY    # install an OPM package from GitHub
opm list
opm verify PACKAGE
opm tui
```

## Documentation

| For | Read |
| --- | --- |
| New users | [Installation](docs/INSTALLATION.md), [Quick start](docs/QUICKSTART.md), [User guide](docs/USER_GUIDE.md) |
| Interfaces | [TUI guide](docs/TUI_GUIDE.md), [IDE guide](docs/IDE_GUIDE.md) |
| Reference | [Commands](docs/COMMAND_REFERENCE.md), [Configuration](docs/CONFIGURATION.md), [Troubleshooting](docs/TROUBLESHOOTING.md) |
| Developers | [Developer guide](docs/DEVELOPER_GUIDE.md), [Publishing](docs/PACKAGE_PUBLISHING.md) |

## Heads up

The docs swear a bit. They also admit what doesn’t work and what hasn’t been fully checked: [What didn’t make the cut](docs/WHAT_DIDNT_MAKE_THE_CUT.md).

## Project

[Changelog](CHANGELOG.md) · [Roadmap](ROADMAP.md) · [Contributing](CONTRIBUTING.md) · [Security](docs/SECURITY.md) · [MIT License](LICENSE)

The source tree is version 0.2.0. Check the [releases page](https://github.com/Reingl/OPM/releases) for what has been published.
