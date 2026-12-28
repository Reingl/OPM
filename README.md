OPM — Open Package Manager

<div align="center"> ██████╗ ██████╗ ███╗   ███╗
██╔═══██╗██╔══██╗████╗ ████║
██║   ██║██████╔╝██╔████╔██║
██║   ██║██╔═══╝ ██║╚██╔╝██║
╚██████╔╝██║     ██║ ╚═╝ ██║
 ╚═════╝ ╚═╝     ╚═╝     ╚═╝

       OPEN PACKAGE MANAGER

One package manager. Full control.

A modern Rust-based package manager for Termux and Linux.

"Installation" (docs/INSTALLATION.md) ·
"Documentation" (docs/README.md) ·
"GitHub Releases" (https://github.com/Reingl/OPM/releases) ·
"Report a Bug" (https://github.com/Reingl/OPM/issues)

</div>---

About OPM

OPM is an open-source package manager built to make installing, managing, verifying, and publishing software easier.

Designed with Android's Termux environment and Linux in mind, OPM brings package management, repository support, dependency handling, and a customizable terminal experience together.

What makes OPM different?

- Package management — Install, inspect, verify, upgrade, and remove packages.
- Repository support — Discover packages through OPM-compatible repositories.
- Dependency resolution — Automatically resolve declared runtime dependencies.
- Verified downloads — SHA-256 package integrity verification.
- Developer publishing — Build and publish packages through OPM.
- Self-update — Check for and install newer OPM releases.
- Customizable terminal UI — A configurable experience beyond ordinary command output.

---

Documentation

Everything is organized into dedicated guides. Choose the section that matches what you're trying to do.

Getting started

Guide| Description
"Installation Guide" (docs/INSTALLATION.md)| Install OPM on Termux or Linux.
"Quick Start" (docs/QUICKSTART.md)| Learn the essential commands and get started.
"User Guide" (docs/USER_GUIDE.md)| Install, manage, verify, upgrade, and remove packages.

For developers

Guide| Description
"Developer Guide" (docs/DEVELOPER_GUIDE.md)| Create, build, and publish OPM packages.
"Package Manifest" (docs/PACKAGE_MANIFEST.md)| Understand "opm.toml" and package metadata.
"Changelog Format" (docs/CHANGELOG.md)| Document package releases and changes.
"Repository Guide" (docs/REPOSITORIES.md)| Create and maintain OPM package repositories.

Advanced documentation

Guide| Description
"Configuration" (docs/CONFIGURATION.md)| Configure OPM and customize its behavior.
"Security" (docs/SECURITY.md)| Understand checksum verification and security practices.
"Self-Update" (docs/SELF_UPDATE.md)| Manage OPM updates.
"Command Reference" (docs/COMMANDS.md)| Browse available commands and options.
"Troubleshooting" (docs/TROUBLESHOOTING.md)| Find solutions to common problems.

Project information

Resource| Description
"Roadmap" (ROADMAP.md)| See planned features and development direction.
"Changelog" (CHANGELOG.md)| Follow OPM project releases.
"Contributing" (CONTRIBUTING.md)| Learn how to contribute.
"License" (LICENSE)| Read the project's license.

---

Supported environments

Environment| Architecture
Android / Termux| "aarch64"
Linux| "aarch64"
Linux| "x86_64"

Check the release assets for the appropriate build before installing.

---

Quick look

# Check OPM version
opm --version

# Find available packages
opm repo search PACKAGE

# Install a package
opm install PACKAGE

# List installed packages
opm list

# Inspect a package
opm info PACKAGE

# Verify installed files
opm verify PACKAGE

# Update OPM
opm self-update

For complete usage instructions, see the "User Guide" (docs/USER_GUIDE.md).

---

For package developers

Want to distribute your own software through OPM?

Start with the "Developer Guide" (docs/DEVELOPER_GUIDE.md).

It covers:

- Creating package projects.
- Writing package manifests.
- Preparing package archives.
- Managing dependencies.
- Creating changelogs.
- Publishing releases.
- Building and maintaining repository indexes.

---

Project status

OPM is actively developed. Features and command behavior may evolve between releases.

For the latest stable release, visit:

"OPM Releases" (https://github.com/Reingl/OPM/releases)

For bugs, suggestions, or feature requests:

"GitHub Issues" (https://github.com/Reingl/OPM/issues)

---

<div align="center">┌──────────────────────────────────────────┐
│                                          │
│          OPM // OPEN PACKAGE MANAGER     │
│                                          │
│            INSTALL WITH INTENT.          │
│             VERIFY EVERYTHING.           │
│              OWN YOUR PACKAGES.           │
│                                          │
└──────────────────────────────────────────┘

Built with Rust. Made for control.

"Explore OPM on GitHub" (https://github.com/Reingl/OPM)

</div>
