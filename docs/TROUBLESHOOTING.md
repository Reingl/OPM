# Troubleshooting

> Something broke. Shit happens. Start with `opm doctor`.

Start with `opm doctor`, then `opm logs --latest`.

| Problem | What to try |
| --- | --- |
| `opm: command not found` | Check the install folder is on `PATH` |
| Installed program not found | Add the [package root’s bin folder](INSTALLATION.md#path-for-installed-packages) to `PATH` |
| Configuration ignored | Use `~/.config/OPM/config.toml`, then `opm config-check` |
| Custom aliases do nothing | They are [not active](CONFIGURATION.md#accepted-but-not-acted-on-in-020) in 0.2.0 |
| GitHub rate limit or 401 | Set or renew `OPM_GITHUB_TOKEN` |
| `Release is missing asset` | The repository is not an OPM package; consider `--prebuilt` |
| Unresolved dependencies | Install them first, or use a repository that provides them |
| `install PACKAGE` finds nothing | Run `opm repo list` and `opm repo sync` |
| Upgrade shows nothing | Sync repositories; GitHub installs use `install --upgrade` |
| Verification fails | Do not run the files. Find out why they changed before reinstalling |
| No sound | Install `mpv`; run `opm doctor`; copy `assets/audio` as in [Installation](INSTALLATION.md) |
| Garbled characters | Set `OPM_ASCII=1` |
| TUI or IDE will not start | Use a real terminal and check `enabled = true` |
| Leftover staging files | `opm cache`, then `opm clean` |
| Download stops after about five minutes | Use a faster connection; downloads cannot resume |
| `Destination already exists` | Choose a new filename for `opm download` |
| `A release already exists for tag` | Use a new version, or upload extra platform files by hand |
| `Ambiguous release assets` | The release has two files for your platform |

When reporting a bug, include `opm --version`, `opm target`, the command and the error. Check the text for secrets first.

## Error codes

| Code | Meaning |
| --- | --- |
| `OPM-C0001` | Unexpected internal panic |
| `OPM-C0002` | Critical self-update failure |
| `OPM-C0003` | Executable rollback failed |
| `OPM-C0004` | Critical installation failure |
| `OPM-C0005` | Critical database failure |
| `OPM-C0006` | Critical filesystem failure |
| `OPM-E0001` | Operation failed |
| `OPM-N0001` | Network unavailable |
| `OPM-N0002` | Repository unavailable |
| `OPM-P0001` | Invalid package manifest |
| `OPM-P0002` | Checksum verification failed |
| `OPM-P0003` | Package not found |
| `OPM-P0004` | Unsupported platform or architecture |
| `OPM-P0005` | Package already installed |
| `OPM-P0006` | Dependency conflict |
| `OPM-R0001` | Automatic recovery failed |
| `OPM-R0002` | Recovery data unavailable |
| `OPM-R0003` | Automatic recovery aborted |
| `OPM-S0001` | Insufficient storage |
| `OPM-S0002` | Permission denied |
| `OPM-S0003` | Installation blocked by security policy |
| `OPM-W0001` | Security risk detected |
| `OPM-W0002` | Archived repository |
| `OPM-W0003` | Unverified repository or artifact |
