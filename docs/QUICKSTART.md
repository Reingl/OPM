# Quick start

> Five steps. If you can’t be bothered reading five steps, honestly, same, but read the damn steps.

Running plain `opm` with no command shows the banner and where to go next.

This assumes OPM is [installed](INSTALLATION.md).

1. Check your setup with `opm doctor`.
2. Look at a GitHub project before installing: `opm analyze OWNER/REPOSITORY`.
3. Install it: `opm install OWNER/REPOSITORY`.
4. Confirm it: `opm list`, then `opm verify PACKAGE`.
5. Remove it when you no longer need it: `opm remove PACKAGE`.

`PACKAGE` is the name shown by `opm list`, which can differ from the repository name. `opm remove` does not ask for confirmation.

Prefer menus? Run `opm tui`. For your system’s own packages, run `opm sys`.

Next: [User guide](USER_GUIDE.md).
