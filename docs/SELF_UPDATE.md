# Self-update

> The prompt defaults to yes, so don’t mash Enter and then act all shocked, damn it.

```sh
opm self-update --check       # look only
opm self-update --changelog   # read release notes
opm self-update               # preview, then ask
```

Updates come from [Reingl/OPM releases](https://github.com/Reingl/OPM/releases). OPM requires a compatible asset and a SHA-256 checksum, verifies the download, checks the new executable’s version, then replaces the executable and runtime assets with rollback on failure.

The prompt defaults to **yes**, so pressing Enter installs. `-y` skips it.

## What a release must contain

- Self-update looks only at the latest full release. Drafts and prereleases are never offered.
- The tag must be a version, such as `v1.2.3`.
- Exactly one asset per platform, named `opm-…` or `opm_…` (or plain `opm`), with the OS and architecture in the name. A second match, such as a raw binary beside the archive, is refused.
- A checksum from `ARCHIVE.sha256`, a `SHA256SUMS`-style file, or GitHub’s own digest. If two disagree, the update stops.
- An archive must hold the executable as `opm` or `bin/opm`, under 128 MiB, with no links.
- Release notes come from an asset named exactly `opm-changelog.toml`, otherwise from the release text.

OPM needs write access to the folder that holds its executable.

## From a local checkout

```sh
opm self-update --source /path/to/OPM
```

This builds with Cargo and refuses to install an older version. Building runs code from that folder, so use only source you trust. It replaces the executable, not the audio assets.

## Recovery

If the new version fails its checks, OPM restores the old executable and assets. You are given a chance to abort that restore. Do not, unless you mean to: the failed program stays in place, and you must copy the preserved `.opm.*.backup` file back yourself using the command shown.

A successful update removes its temporary backup. If one was preserved, `opm rollback` lists it and shows how to restore it. It does not restore anything itself.
