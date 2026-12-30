# Security

## What OPM does

- Verifies SHA-256 checksums for release, repository and self-update downloads.
- Records file hashes so `verify` and `audit` can detect changes.
- Rejects unsafe archive paths and symbolic links in package payloads.
- Requires HTTPS for repository indexes and artifacts.
- Accepts release files only from GitHub’s own hosts, and never follows a redirect on an authenticated upload.
- Sends `OPM_GITHUB_TOKEN` only to GitHub’s API and upload service.
- Redacts known credential patterns in crash reports and IDE output.

## What it does not do

- No package signature verification was found in 0.3.0, despite the `verify_signatures` setting.
- A checksum from the same place as the download does not prove who made it.
- Installed software is not sandboxed. It runs with your permissions.
- `analyze` results are signals, not a security audit.

## Good habits

Install from publishers you trust, avoid running OPM as root for user packages, give tokens the narrowest scope, and review `.opm-ide.toml` in unfamiliar projects.

## Reporting a vulnerability

The repository has no published security policy. Do not post exploit details or secrets in a public issue. Open an issue asking the maintainer for a private contact, or use GitHub’s private reporting if it is enabled.
