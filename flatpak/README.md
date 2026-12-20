# Power Manager as a Flatpak

Power Manager (`net.davidstrauss.PowerManager`) is built and run as a Flatpak.
On Fedora Silverblue nothing has to be installed on the host: the build tool is
itself a Flatpak.

## Build and install

From the root of this repository. Use the installation that has your Flathub remote; `flatpak remotes --show-details` shows whether it's `system` or `user`.

The system installation (Silverblue's usual setup). Flatpak Builder's sandbox can't write into the system installation (`open(O_TMPFILE): Permission denied`), so export to a local repo, bundle it, and install the bundle; the app then uses the system's GNOME runtime:

```sh
flatpak install --system flathub org.flatpak.Builder
flatpak run org.flatpak.Builder --system --install-deps-from=flathub --force-clean --repo=repo build-dir flatpak/net.davidstrauss.PowerManager.json
flatpak build-bundle repo power-manager.flatpak net.davidstrauss.PowerManager
flatpak install --user -y --reinstall power-manager.flatpak
```

`--reinstall` replaces an installed copy even when the version is unchanged, so the same commands install a fresh build over the last one. It also works for the first install.

Or a per-user installation (keeps a second copy of the runtimes):

```sh
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user flathub org.flatpak.Builder
flatpak run org.flatpak.Builder --user --install --install-deps-from=flathub --force-clean build-dir flatpak/net.davidstrauss.PowerManager.json
```

The first build downloads the GNOME 51 SDK and the Rust SDK extension
(`org.freedesktop.Sdk.Extension.rust-stable`), then every crate listed in
`flatpak/cargo-sources.json`. Cargo builds offline from those. `build-dir/` and
`.flatpak-builder/` are build caches; delete them when you like.

## Run

```sh
flatpak run net.davidstrauss.PowerManager
```

Or start "Power Manager" from the app grid.

## Permissions

| Permission | Why |
|---|---|
| `--system-talk-name=org.bluez` | Talk to the chargers over Bluetooth (BlueZ on the system bus) |
| `--share=network` | Sign in to Anker and list the account's chargers |
| `--share=ipc`, `--socket=wayland`, `--socket=fallback-x11`, `--device=dri` | Show the window |
| `--filesystem=~/.gitconfig:ro`, `--filesystem=xdg-config/git/config:ro` | Read Git's `user.name` and `user.email`, read-only, to suggest the contact card's name and email |

The Anker session token and the guest ID go into the keyring through the
Secret portal. The password is never stored. Which port powers this computer
is worked out from `/sys/class/power_supply`, which the sandbox can already read.

## After changing dependencies

When `Cargo.lock` changes, regenerate the offline source list in the dev
container and commit it:

```sh
task flatpak:sources
```

That task downloads a pinned `flatpak-cargo-generator.py` from
flatpak-builder-tools, checks its SHA-256, and runs it in a throwaway Python
venv.
