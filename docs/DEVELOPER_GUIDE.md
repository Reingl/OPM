# Developer guide

> Put your files in `payload/`. Not next to it. In it. Ask me how I fucking know. (Kidding. It’s in the code.)

An OPM package is a `.tar.gz` of files, described by a manifest and released with a checksum.

## Project layout

```text
hello/
├── opm.toml
├── opm-changelog.toml
└── payload/
    └── bin/
        └── hello
```

Everything inside `payload/` is installed relative to the package root, so `payload/bin/hello` becomes `ROOT/bin/hello`.

## Build the example

```sh
mkdir -p hello/payload/bin
cd hello
printf '#!/usr/bin/env sh\necho "Hello from OPM"\n' > payload/bin/hello
chmod +x payload/bin/hello
```

Create [`opm.toml`](PACKAGE_MANIFEST.md) and [`opm-changelog.toml`](CHANGELOG_FORMAT.md) using the examples on those pages. Then:

```sh
opm validate opm.toml
opm publish --check
opm publish --build
```

The archive and `.sha256` file appear in `dist/`.

## Test it before release

Use a throwaway root. Substitute your archive’s real filename:

```sh
opm install dist/hello-1.0.0-linux-x86_64.tar.gz --local --manifest opm.toml --root /tmp/opm-test
opm verify hello --root /tmp/opm-test
/tmp/opm-test/bin/hello
opm remove hello --root /tmp/opm-test
```

On Termux, use a folder under `$HOME` in place of `/tmp`, and `android` in the filename.

## Payload rules

- Regular files and directories only; symbolic links are rejected.
- At least one file.
- Installers accept at most 10,000 entries and 1 GiB expanded.

Two packages cannot install the same path. Do not put `README.md` or `LICENSE` at the top of `payload/`; use `share/NAME/` instead. A root `opm.toml` is not installed from repository installs.

## Platforms

`publish --build` labels the archive with the host’s OS and architecture. It does not cross-compile. Build each target on a matching machine, and do not label a native binary for a platform it cannot run on.

Next: [Publishing](PACKAGE_PUBLISHING.md). To work on OPM itself, see [Contributing](../CONTRIBUTING.md).
