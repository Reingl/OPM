# Your own repository

You need `git`, `gh` (signed in with `gh auth login`) and `python`.

```sh
opm myrepo init OWNER/my-opm-repo     # makes the folder
# create that public repository on GitHub
opm myrepo add ~/my-project           # builds and adds a package
opm myrepo publish                    # uploads, updates the index, pushes
opm myrepo bind OWNER/my-opm-repo --dir my-opm-repo   # use it as a source
opm repo sync
opm myrepo status
```

The project needs `opm.toml`, `opm-changelog.toml` and `payload/`. See the [developer guide](DEVELOPER_GUIDE.md).

To update a package, raise its version and run `add` and `publish` again. Keep the `dist/` folder: the index lists only the archives in it. Run `add` on each device to include each platform.

`publish` commits everything in the repository folder, so keep secrets out of it.

The same actions are in the TUI under **Build & Publish**, option 6.
