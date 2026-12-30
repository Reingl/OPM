# Configuration

> Some settings work. Some just sit there looking pretty and doing jack shit. I’ve marked which is which.

The default file is `~/.config/OPM/config.toml` (note the capitals). It is optional. Use `--config FILE` for another one, and `opm config-check` to validate it.

```toml
format_version = 1

[install]
# default_root = "/home/you/opm-root"
confirm_warnings = true

[audio]
enabled = true
master_volume = 80        # 0 to 150

[tui]
intro_enabled = false
mouse_support = true

[ui]
theme = "console"         # console, ps1-ps4, abyss, phosphor, minimal, mono
progress_style = "bar"    # bar, blocks, compact
unicode = "auto"          # auto, always, never

[ide]
theme = "ps-console"
tab_width = 4             # 1 to 16
```

## Settings that take effect

| Section | Keys |
| --- | --- |
| `interface` | `personality` (`auto`, `pacman`, `apt`, `dnf`, `apk`, `termux`, `custom`), `auto_detect` |
| `install` | `default_root`, `confirm_warnings` (used with `install --analyze`) |
| `sys` | `backend`, `privilege_helper`, `custom_backends` |
| `repositories` | `sources`, see [Repositories](REPOSITORIES.md) |
| `tui` | `enabled`, `mouse_support`, `intro_enabled`, `intro_animation`, `intro_sound` |
| `ui` | `theme`, `progress_style`, `unicode`, `animation`, `reduced_motion`, `adaptive_progress_color` |
| `audio` | `enabled`, `master_volume`, `waiting_ambience`, `charging_layer`, `stage_sounds`, `completion_sound`, `error_sounds`, `progress_blips`, `directory` |
| `ide` | `enabled`, `theme`, `tab_width`, `insert_spaces`, `show_line_numbers`, `auto_indent`, `bracket_matching`, `auto_save_recovery`, `max_open_tabs`, `show_hidden_files`, `tasks`, `plugins` |

`personality` changes what OPM reports. It does not currently change command syntax.

## Accepted but not acted on in 0.3.0

The parser accepts these, but they do not change behavior. Do not rely on them.

- `[commands]` and `[shortcuts]`, including those in `config.example.toml`. The alias parser is not connected to the command line.
- `[github]`, `[build]`, `[helper]`, `[dev]`, `[release]`.
- `security.verify_checksums`, `verify_signatures`, `strict_platform_check`. Checksum and platform checks are built into the install code, and no signature verification was found.
- `interface.default_mode`, `learning_mode` (displayed only).
- `install.allow_source_build`, `ide.word_wrap`, `ide.keybindings` (displayed only).

- `build_command`, `test_command`, `run_command` and `name` in `.opm-ide.toml`.

`security.hash_algorithm` must be `sha256`.

## Environment variables

| Variable | Purpose |
| --- | --- |
| `OPM_GITHUB_TOKEN` | GitHub API access and publishing |
| `OPM_DATA_DIR` | Data directory (otherwise `$XDG_DATA_HOME/opm` or `~/.local/share/opm`) |
| `OPM_AUDIO_DIR` | Audio asset directory |
| `OPM_AUDIO` | `0`, `off`, `false` or `no` turns sound off |
| `OPM_AUDIO_VOLUME` | Volume override |
| `NO_COLOR` | Turn off color |
| `OPM_ASCII` | Force ASCII output |
| `OPM_REDUCED_MOTION` | Reduce animation |

The default package root is under `~/.local/share/opm/root` and does not follow `OPM_DATA_DIR`.
