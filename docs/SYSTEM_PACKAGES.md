# System packages

> This is your distro’s package manager wearing an OPM hat. If `apt` breaks, don’t look at me like that.

`opm sys` passes operations to your host’s package manager. These packages do not appear in `opm list`, and `opm verify` does not cover them.

```sh
opm sys                    # show the detected backend
opm sys search git
opm sys info git
opm sys install git
opm sys remove git
opm sys update             # refresh metadata
opm sys upgrade
opm sys list
opm sys clean              # clear the native cache
```

`install`, `remove`, `update`, `upgrade` and `clean` show the planned command and ask first. `-y` skips the question.

## Backends

Built in: `pkg` (Termux), `apt`, `pacman`, `dnf`, `apk`. Choose one explicitly if detection is wrong or ambiguous:

```toml
[sys]
backend = "auto"
privilege_helper = "auto"   # auto, sudo, doas or none
```

OPM never runs Termux `pkg` through `sudo`. On other systems it uses `sudo` or `doas` when an operation needs it.

## Custom backend

Arguments are passed directly, without a shell.

```toml
[sys]
backend = "my-pm"

[sys.custom_backends.my-pm]
executable = "my-pm"
needs_privileges = true
search = ["search", "{package}"]
info = ["info", "{package}"]
install = ["install", "{package}"]
remove = ["remove", "{package}"]
update = ["update"]
upgrade = ["upgrade"]
list = ["list"]
clean = ["clean"]
```
