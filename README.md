OPM — Open Package Manager

A modern, Rust-based package manager for Termux and Linux.

OPM provides a unified way to install, manage, verify, update, and publish software packages.

"Installation" (docs/INSTALLATION.md) · "User Guide" (docs/USER_GUIDE.md) · "Developer Guide" (docs/DEVELOPER_GUIDE.md) · "Documentation" (docs/README.md)

"GitHub Releases" (https://github.com/Reingl/OPM/releases) · "Report an Issue" (https://github.com/Reingl/OPM/issues)

---

About

OPM is designed to make package management accessible to both everyday users and software developers.

It combines package installation, dependency resolution, repository management, SHA-256 verification, publishing tools, and a customizable terminal interface.

Features

- Package Management: Install, inspect, verify, upgrade, and remove software.
- Dependency Resolution: Automatically resolve declared runtime dependencies.
- Package Repositories: Discover and install packages through OPM-compatible indexes.
- Integrity Verification: Verify downloaded archives using SHA-256.
- Package Publishing: Build and publish packages through OPM.
- Self-Update: Check for and install newer OPM releases.
- Customizable Interface: Configure the terminal experience to your preference.

Documentation

Choose a guide to get started.

Getting Started

- "Installation" (docs/INSTALLATION.md) — Install OPM on Termux or Linux.
- "Quick Start" (docs/QUICKSTART.md) — Learn the essential commands.
- "User Guide" (docs/USER_GUIDE.md) — Manage packages and repositories.

Developer Documentation

- "Developer Guide" (docs/DEVELOPER_GUIDE.md) — Build and publish packages.
- "Package Manifest" (docs/PACKAGE_MANIFEST.md) — Configure package metadata with "opm.toml".
- "Changelog Format" (docs/CHANGELOG.md) — Document package releases.
- "Repository Guide" (docs/REPOSITORIES.md) — Create and maintain package repositories.

Advanced Guides

- "Configuration" (docs/CONFIGURATION.md) — Customize OPM.
- "Security" (docs/SECURITY.md) — Understand package verification and security.
- "Self-Update" (docs/SELF_UPDATE.md) — Update the OPM executable.
- "Command Reference" (docs/COMMANDS.md) — Explore available commands.
- "Troubleshooting" (docs/TROUBLESHOOTING.md) — Resolve common problems.

Project Resources

- "Project Changelog" (CHANGELOG.md) — Follow OPM releases.
- "Roadmap" (ROADMAP.md) — Explore planned features.
- "Contributing" (CONTRIBUTING.md) — Learn how to contribute.
- "License" (LICENSE) — Review the project's license.

Supported Platforms

OPM currently targets:

- Android / Termux: ARM64 ("aarch64")
- Linux: ARM64 ("aarch64") and x86-64 ("x86_64")

Check the "latest releases" (https://github.com/Reingl/OPM/releases) for available binaries and platform compatibility.

Quick Start

Check your OPM installation:

opm --version

Search for a package:

opm repo search PACKAGE

Install a package:

opm install PACKAGE

List installed packages:

opm list

Verify an installation:

opm verify PACKAGE

For complete instructions, see the "User Guide" (docs/USER_GUIDE.md).

For Developers

Want to distribute your own software through OPM?

The "Developer Guide" (docs/DEVELOPER_GUIDE.md) explains how to:

- Create an OPM package.
- Write package manifests.
- Define dependencies.
- Prepare release archives.
- Generate SHA-256 checksums.
- Publish packages.
- Maintain a package repository.

Contributing

Contributions, bug reports, and suggestions are welcome.

Read the "Contributing Guide" (CONTRIBUTING.md) before submitting changes.

Project Status

OPM is actively developed. Features and commands may change between releases.

For the latest version, visit "GitHub Releases" (https://github.com/Reingl/OPM/releases).

---

OPM — Open Package Manager

Built with Rust. Made for control.

"GitHub Repository" (https://github.com/Reingl/OPM)
