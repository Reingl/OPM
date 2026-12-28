# Publishing

![Publishing flow](../assets/documentation/diagrams/publishing.svg)

## Publish a package to GitHub

Create a token with read and write access to the repository’s contents. Set it in your shell without saving it to a file:

```sh
read -rs OPM_GITHUB_TOKEN && export OPM_GITHUB_TOKEN
opm publish --check
opm publish --build --repository OWNER/REPOSITORY
```

OPM creates the tag `NAME-vVERSION`, uploads the archive, checksum, manifest and changelog to a draft, then publishes it. If an upload fails, the release stays a draft.

Keep the manifest filename `opm.toml`. Users install with `opm install OWNER/REPOSITORY`, which reads the repository’s latest release, so one repository per package is the safest layout.

To offer the package through an index, add an entry as shown in [Repositories](REPOSITORIES.md).

## Release OPM itself

For maintainers, run from the source root on Android or Linux:

```sh
opm release --check
opm release --build
opm release --build --repository OWNER/REPOSITORY --draft
```

The version in the changelog must match the running `opm`. The archive contains the executable, runtime and audio assets, and `README.md` and `LICENSE`. Files go to `dist/releases/` and are never overwritten.

`--prerelease` marks a prerelease. `--index-file opm-index.toml` updates a local index after a verified, non-draft publication. A later `release` needs a new output directory if the files already exist.
