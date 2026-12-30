# Changelog

## 0.8.0

- `.oplugin` plugins, with examples.
- `opm myrepo` for your own repository.
- `opm report` and the `!` key.
- Source builds are offered when there is no release at all.

## 0.7.1

- Fixed the theme cycling order, and removed two compiler warnings.

## 0.7.0

- TUI themes `ps1`–`ps4`, each with its own colors and motif.
- Redesigned intro with a system check and progress bar.

## 0.6.0

- Source builds for Rust, Go, Python and Node.js tools.
- IDE settings tab, tappable tabs, and the theme is restored after restarting.
- Declining recovery no longer asks again.
- `make-index.py --upload`, plus index and source install entries in the TUI.

## 0.5.0

- IDE settings screen (Ctrl+P or `,`), saved between sessions.
- Nano-style keys, and Ctrl+S / Ctrl+Q now work.
- Built-in `file-stats` plugin and [plugin guide](docs/PLUGINS.md).
- GitHub Sign-in and Build & Publish in the TUI.

## 0.4.1

- `opm remove` asks before removing a package others depend on. `-y` skips the question.
- Custom IDE tasks show live output, and Esc stops them.

## 0.4.0

GitHub sign-in with an encrypted token, and IDE builds that show progress.

- `opm auth` signs in with the GitHub CLI and encrypts the token.
- `opm publish` accepts `--draft` and `--prerelease`.
- IDE build actions show live output, and Esc stops them.

## 0.3.0

Redesigned terminal interface built for phone screens.

- Number keys 1-9 open dashboard entries.
- New dashboard with a compact system card.
- Key hints wrap, and the highlighted row stays on screen.

## 0.2.1

- `--prebuilt` installs bare release programs and accepts repository names with dots.
- Automatic dependencies are recorded as such.
- Ctrl+Q quits the IDE, and old TUI errors no longer carry between screens.
- Fixed a repository classification mistake with nested `.gitignore` files.
- Added `tools/make-index.py`.

## 0.2.0

OPM 0.2.0 milestone: integrated IDE Studio, unified runtime assets, hardened security, transactional self-update rollback, and multi-repository dependency resolution.

### Features

- Add integrated OPM IDE (opm ide and TUI IDE Studio) with syntax-highlighted multi-tab editor, file explorer, terminal sessions, Cargo/multi-language build & diagnostics, credential-safe Git, project search, symbol index, templates, tasks, and plugins.
- Include all required audio and runtime assets in unified OPM release archives with manifest and SHA-256 verification.
- Add opm doctor, opm audit, opm repair, opm cache, opm clean, opm logs, opm sysinfo, opm rollback, and opm upgrade commands.
- Add opm github search/info/refine discovery and opm repo multi-repository index management.
- Add [ide] configuration section and per-workspace .opm-ide.toml settings with backward compatibility.

### Fixes

- Roll back both executable and runtime assets together when self-update verification fails.
- Connect transitive dependency resolution to repository installation and upgrade flows.
- Enforce config.tui.enabled whenever launching the interactive TUI.
- Surface post-publish GitHub release verification errors instead of silently ignoring them.
- Restore installation consistency when package receipt creation fails.
- Rework the M glyph in the OPM startup intro, compact wordmark, and sysinfo banner so it reads clearly as M instead of N.
- Report wrapper debugger scripts (rust-gdb/rust-lldb) accurately as unavailable when gdb/lldb are not installed.
- Improve audio asset discovery and resilience to missing or corrupted assets without interrupting package management.

### Improvements

- Introduce unified release archives containing the executable, runtime manifest, checksums, and audio resources.
- Consolidate platform and Termux environment detection.
- Preserve backward compatibility with existing OPM 0.1.x configurations and installations.
- Maintain pure-Rust zero-heavy-dependency TUI and IDE architecture suited for Android/Termux and Linux.

### Security

- Enforce HTTPS-only downloads on port 443 with redirect limits and downgrade rejection.
- Harden GitHub API and search clients with bounded redirects, exact host validation, and final URL verification.
- Validate repository names across cache, inspect, add, remove, sync, verify, and TUI removal operations.
- Enforce decompressed-size and entry-count limits during runtime and unified archive verification.
- Reject embedded URL credentials.
- Redact GitHub tokens, Bearer authorization headers, Cookie, Set-Cookie, Proxy-Authorization, and X-API-Key values in diagnostic reports and IDE output.
- Mask credentials in Git remote URLs and enforce GIT_TERMINAL_PROMPT=0.

### Other

- Preserve the existing audio playback engine, audio settings, and cinematic startup intro.
- Target Android/Termux and Linux (aarch64 and x86_64).

## 0.1.13

Unified release archives with audio assets, diagnostics commands, installation reliability and security improvements. See the [release notes](https://github.com/Reingl/OPM/releases/tag/v0.1.13).

## 0.1.12

Feature, package-management, and stability update.

### Features

- Add GitHub repository analysis to assess software installability and repository suitability.
- Add repository maintenance and archive-status assessment.
- Add package upgrades with backup and rollback.
- Add detailed information for installed packages.
- Add SHA-256 integrity verification for installed packages.

### Fixes

- Keep completed download progress visible in the installation panel.
- Report download progress as 100% when installation completes, including very fast downloads.

### Improvements

- Expand terminal installation and operation feedback.
- Add the --no-audio option to disable audio cues.
- Add the --reduced-motion option to disable terminal animations and transitions.
- Generate GitHub release descriptions from the validated TOML changelog.
- Use consistent Markdown release notes for OPM and package releases.
- Omit empty changelog categories from generated Markdown.

### Security

- Add SHA-256 receipt verification for installed packages.

### Other

- The TOML changelog remains the single source of truth for release notes.
- This release targets Android AArch64.

## 0.1.1

Experimental Android AArch64 prerelease. See the [release notes](https://github.com/Reingl/OPM/releases/tag/v0.1.1).

## 0.1.0

OPM's first functional package manager release, introducing real package installation, removal, verified distribution, persistent tracking, and self-updates.

### Features

- Added real package installation from GitHub OWNER/REPOSITORY releases.
- Added installed-package listing with versions and source repositories.
- Added package removal using recorded file ownership.
- Added persistent SQLite-based installation tracking.
- Added isolated installation roots through the --root option.
- Added package manifest validation and host compatibility checks.
- Added reproducible package archive creation and platform-specific artifact naming.
- Added SHA-256 checksum generation and verification.
- Added GitHub release publishing and package distribution workflows.
- Added OPM self-update discovery and semantic version comparison.
- Added platform-specific self-update asset selection.
- Added release changelog previews before updating.
- Added verified self-update downloads and staged executable replacement.
- Added backup and rollback handling for failed self-update replacements.
- Added explicit confirmation and non-modifying update-check modes.
- Added reusable package archive, package management, and self-update modules.

### Fixes

- Hardened download redirect handling and trusted-host validation.
- Improved archive extraction safety and path validation.
- Improved recovery when executable replacement fails.

### Improvements

- Expanded GitHub provider support for release metadata and publishing.
- Added structured release changelog validation.
- Added terminal progress indicators and operation feedback.
- Improved CLI command descriptions and status reporting.

### Breaking changes

- Introduces the initial functional package-manager command interface.

### Security

- Require SHA-256 verification before accepting package and self-update artifacts.
- Restrict downloads to trusted GitHub asset hosts.
- Validate archive paths before extraction.
- Preserve the existing executable when self-update replacement fails.

### Other

- Automatic dependency resolution and installation are not yet implemented.
- Package upgrade and complete dependency lifecycle management remain future work.
- The initial self-release workflow builds an artifact for the current host platform.
- This release includes an Android AArch64 build artifact.
