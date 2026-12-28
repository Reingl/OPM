# Changelog format

> All eight lists, even the empty ones. Yes, it’s annoying as hell.

Publishing requires a TOML changelog, by default `opm-changelog.toml`.

```toml
format_version = 1
package = "hello"
version = "1.0.0"
summary = "First release."

[changes]
features = ["Added the hello command."]
fixes = []
improvements = []
breaking_changes = []
security = []
deprecated = []
removed = []
other = []
```

All eight lists must be present, even when empty. Entries and the summary cannot be blank. For packages, `package` and `version` must match `opm.toml`. For OPM releases, `package` is `opm` and `version` matches the build.

OPM turns this file into the GitHub release description and leaves out empty sections.
