# OpenMD updates and file association

## Update channel

OpenMD is distributed from GitHub Releases:

- Releases: <https://github.com/xiaoyangtx996/OpenMD/releases>
- Latest-release API (what the checker queries):
  `https://api.github.com/repos/xiaoyangtx996/OpenMD/releases/latest`

There is no auto-updater and no background phone-home: nothing
checks for updates unless you ask. To check from the command line:

```sh
openmd --check-update
# OpenMD 15.0.0 is the latest release.
# — or —
# OpenMD 15.1.0 is available (you have 15.0.0):
# https://github.com/xiaoyangtx996/OpenMD/releases/tag/v15.1.0
```

`--check-update` makes one HTTPS request to the GitHub API above,
compares the latest release tag with the built-in version
(`openmd --version`), prints the result, and exits (0 = up to date
or newer, 1 = update available, 2 = check failed, e.g. offline).
It never downloads or installs anything by itself.

To update, download the new release asset for your platform from
the Releases page and install it the same way as the first install
(`packaging/INSTALL.md` for the tarball, `sudo apt install
./openmd_<version>_<arch>.deb` for the Debian package built by
`packaging/build-deb.sh`). Settings, dictionaries and drafts live
in `~/.config/openmd/` and are untouched by updating the binary.

Release assets are versioned `v<major>.<minor>.<patch>` and the
binary reports the same number via `openmd --version`, so the two
can always be compared directly.

## File association (Linux)

The shipped `openmd.desktop` declares
`MimeType=text/markdown;text/x-markdown;` and `Exec=openmd %F`, so
once it is installed (the .deb puts it in
`/usr/share/applications/`, the tarball instructions put it in
`~/.local/share/applications/`) OpenMD appears in file-manager
"Open With" menus for `.md` files, and double-clicking opens every
selected file in its own window (`openmd a.md b.md c.md` does the
same from a terminal).

Installing OpenMD does not make it the *default* Markdown editor —
that stays your choice:

```sh
xdg-mime default openmd.desktop text/markdown
xdg-mime default openmd.desktop text/x-markdown
```

Undo by pointing the same commands at your previous editor's
`.desktop` file.
