# Troubleshooting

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
| No sound | Run `opm doctor`; copy `assets/audio` as in [Installation](INSTALLATION.md) |
| Garbled characters | Set `OPM_ASCII=1` |
| TUI or IDE will not start | Use a real terminal and check `enabled = true` |
| Leftover staging files | `opm cache`, then `opm clean` |

When reporting a bug, include `opm --version`, `opm target`, the command and the error. Check the text for secrets first.
