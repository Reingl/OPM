# Plugins (`.oplugin`)

A plugin is one TOML file. It can add commands, IDE tools, a TUI theme, replacement sounds and editor presets.

```sh
opm plugin add examples/plugins/cli-health.oplugin
opm plugin list
opm x health
opm plugin remove cli-health
```

OPM shows what a plugin can run and asks before installing it. Changes apply the next time OPM starts.

## Format

Start from [`everything.oplugin`](../examples/plugins/everything.oplugin), which uses every attribute.

| Section | Fields | Where it shows |
| --- | --- | --- |
| top level | `format_version`, `name`, `version` (required), `description`, `author` | `opm plugin list` |
| `[[commands]]` | `name`, `executable`, `args`, `description`, `tui` | `opm x NAME`; TUI if `tui = true` |
| `[[ide]]` | `name`, `executable`, `args`, `description` | IDE Tools, Plugins |
| `[theme]` | `name` (starts with `x-`), `border`, `accent`, `highlight` | TUI Settings, UI theme |
| `[sounds]` | built-in file name = your file | Replaces that sound |
| `[settings]` | `tab_width`, `insert_spaces`, `auto_indent`, `line_numbers` | IDE starting values |

Commands receive `OPM_BIN` and `OPM_DATA_DIR`. IDE tools receive `OPM_IDE_WORKSPACE` and `OPM_IDE_ACTIVE_FILE`.

Sound names you can replace include `confirm.mp3`, `stage-complete.mp3` and `option-select.mp3`. Put your files beside the `.oplugin` file when adding it.

Settings you save in the IDE override plugin presets.

## Included examples

In [`examples/plugins/`](../examples/plugins): five each of `ide-`, `cli-`, `tui-`, `theme-`, `sounds-` and `settings-`, plus `everything`.

## Workspace plugins

A single project can still add IDE tools in `.opm-ide.toml` with `[[plugins]]` blocks (`name`, `executable`, `args`, `enabled`, `description`).

> **Warning:** plugins run programs with your permissions. Install only ones you have read.
