# Self-update

```sh
opm self-update --check       # look only
opm self-update --changelog   # read release notes
opm self-update               # preview, then ask
```

Updates come from [Reingl/OPM releases](https://github.com/Reingl/OPM/releases). OPM requires a compatible asset and a SHA-256 checksum, verifies the download, checks the new executable’s version, then replaces the executable and runtime assets with rollback on failure.

The prompt defaults to **yes**, so pressing Enter installs. `-y` skips it.

## From a local checkout

```sh
opm self-update --source /path/to/OPM
```

This builds with Cargo and refuses to install an older version. Building runs code from that folder, so use only source you trust. It replaces the executable, not the audio assets.

## Recovery

A successful update removes its temporary backup. If one was preserved, `opm rollback` lists it and shows how to restore it. It does not restore anything itself.
