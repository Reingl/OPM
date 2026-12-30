# Publishing

> Never paste your token into a file. Seriously, don’t be that asshole.

![Publishing flow](../assets/documentation/diagrams/publishing.svg)

## Publish a package to GitHub

Sign in once with the GitHub CLI and encrypt the token with a passphrase:

```sh
pkg install gh gnupg
opm auth login
opm auth encrypt
gh auth logout
```

The last line removes `gh`’s own copy, which on Termux may be a plain file. Publishing then asks for your passphrase (`gpg` may remember it for a short while). `OPM_GITHUB_TOKEN`, if set, takes priority. Searching and analysis still use only that variable.

```sh
opm publish --check
opm publish --build --repository OWNER/REPOSITORY
```

OPM creates the tag `NAME-vVERSION`, uploads the archive, checksum, manifest and changelog to a draft, then publishes it. If an upload fails, the release stays a draft.

### Limits to know first

> **Warning:** `publish` and `release` refuse a tag that already has a published release. You cannot run them again on a second machine to add another platform to the same release. Upload extra builds and their `.sha256` files on GitHub by hand.

- A failed upload leaves a draft. Delete it on GitHub before retrying, or you may collect extra drafts.
- Versions with `+` build metadata cannot be published.
- Asset names may use letters, digits, `-`, `_` and `.` only.
- Each upload must finish within five minutes. On slow mobile data, that matters.

Keep the manifest filename `opm.toml`. Users install with `opm install OWNER/REPOSITORY`, which reads the repository’s latest release, so one repository per package is the safest layout.

To offer the package through an index, add an entry as shown in [Repositories](REPOSITORIES.md).

If you upload assets by hand, name the checksum `ARCHIVE.sha256`. Self-update also accepts `SHA256SUMS`, `SHA256SUMS.txt` or `checksums.txt`.

## Release OPM itself

For maintainers, run from the source root on Android or Linux:

```sh
opm release --check
opm release --build
opm release --build --repository OWNER/REPOSITORY --draft
```

The version in the changelog must match the running `opm`. The archive contains the executable, runtime and audio assets, and `README.md` and `LICENSE`. Files go to `dist/releases/` and are never overwritten.

Keep the changelog filename `opm-changelog.toml`, or self-update will not read it as a structured changelog. `--prerelease` marks a prerelease, which self-update ignores. `--index-file opm-index.toml` updates a local index after a verified, non-draft publication. A later `release` needs a new output directory if the files already exist.
