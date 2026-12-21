# Power Manager

A GNOME app (Rust, GTK4, libadwaita), shipped as a Flatpak, for monitoring and configuring Anker Prime chargers over Bluetooth, without the Anker phone app. It currently supports the **A2687 (160W Prime Charger)**:

- live per-port voltage, current, and power;
- brightness, port on/off, charging mode, screen-off time, orientation, and automatic rotation;
- automatic detection of which port powers this computer;
- experimental, not yet tested on a charger: firmware updates and a custom screen picture, either a picture file or a lost-and-found contact card with a QR code.

You can sign in with your Anker account, or use it without one (guest mode).

This is an unofficial project, not affiliated with Anker. What's done and what's planned is in [docs/ROADMAP.md](docs/ROADMAP.md). How the chargers talk, including what has and hasn't been confirmed on hardware, is in [docs/protocol/anker-prime.md](docs/protocol/anker-prime.md).

## Supported chargers

| Model | Support |
|---|---|
| A2687, Anker Prime Charger (160W) | Full: live readings and settings, tested on hardware |
| A1340, Anker Prime Power Bank (27,650mAh, 250W) | Detected only: listed as "Not supported yet" when seen nearby or in your Anker account; no connection |
| A2345, Anker Prime Charger (250W) | Detected only: listed as "Not supported yet" when your Anker account has one; no connection |
| A91B2, Anker Prime Charging Station (240W) | Detected only, as the A2345 |
| A120J, A25X7, A1903, A110A/B/G, A1341, A2692/3/7 | Detected only, as the A2345 |

The app never sends anything to a model that has not been tested. Other Anker devices seen nearby show as "model not recognized". If you own one of the other models, the read-only [`prime-probe`](tools/prime-probe/README.md#testing-a-model-other-than-the-a2687) can collect what's needed to support it.

## Screenshots

| Charger page | Charger page, dark style |
|:---:|:---:|
| ![Power Manager's charger page in the light style: the laptop on port C1, marked as this computer with a 96% match from a load test two minutes ago, drawing about 62 W at 20 V; a phone on C2 at about 16 W; C3 idle; and below them a graph of each port's power over the last 10 minutes with the current, average, and peak watts per port](docs/screenshots/charger-light.png) | ![The same charger page in the dark style: C1 (this computer) at about 62 W, C2 at about 16 W, C3 idle, and the 10-minute power graph](docs/screenshots/charger-dark.png) |

| Contact card | On the charger's screen |
|:---:|:---:|
| ![The Screen Picture group with the source set to Contact Card: the heading If Found, Please Contact, the name Alex Example, the email alex@example.com, and the phone number +1 415-555-0132, each shown as text; below, a 240 by 240 preview with the heading, the name in large type, the email, the phone number, and a contact (MECARD) QR code that adds Alex as a contact (QR code version 5-M, 4 px per module), the note to scan the preview with a phone's camera before uploading, and an Upload to Charger button](docs/screenshots/contact-card.png) | ![The contact card as the charger's screen shows it, enlarged 2 times: the heading If Found, Please Contact, Alex Example in bold, alex@example.com, and +1 415-555-0132 above a black and white QR code that fills the lower part of the screen](docs/screenshots/contact-card-on-charger.png) |

| Travel mode | Airplane networks |
|:---:|:---:|
| ![Travel mode switched on by the airplane Wi-Fi United_Wi-Fi, with 45 W for the laptop port within a 65 W total budget; the applied limits read C1 45 W (this computer), C2 20 W, C3 off, and the user's own charging setup is saved to come back when travel mode ends; below, the Airplane Network switch and the Airplane Networks row](docs/screenshots/travel-mode.png) | ![The Airplane Networks editor: how automatic and offer-only networks work; the user's own networks, Condor WiFi (turns travel mode on) and SkyLounge Guest (only offers travel mode), each with edit and remove buttons, and below them the built-in in-flight network names with their airlines, each with a switch](docs/screenshots/airplane-networks.png) |

| Chargers | Finding this computer's port |
|:---:|:---:|
| ![The Chargers page: the Anker account demo@example.com with its Prime Charger (160W), an A2687 in Bluetooth range; below, the preferences Detect This Computer's Port and Show Power History, both on, and the Travel Mode group with Run in Background off and Airplane Networks, all 21 built-in names on](docs/screenshots/chargers.png) | ![Finding This Computer's Port, after the switch test with the laptop alone on the charger: a check mark and C1 powers this laptop, confirmed, because the laptop went onto battery a fraction of a second after C1 was switched off and C1 is back on, with a Check Again button and a close button for the group; below, Details and a row to stop doing this automatically, and in the Charger group This Computer's Port reads C1, confirmed, checked just now](docs/screenshots/this-computer-detection.png) |

| Firmware update in progress | Firmware update confirmation |
|:---:|:---:|
| ![The Firmware group during an experimental update: installed version v1.6.1.0, version v1.7.0.0 available (1.2 MB, downloaded and verified), release notes, and a progress row reading Sending the update, 40%, less than a minute left, with a Cancel button and a progress bar; the group's description explains that Cancel stops sending at once and the charger should keep its current firmware](docs/screenshots/firmware-update.png) | ![The confirmation dialog for an experimental firmware update, titled Install Firmware v1.7.0.0: a warning that installing firmware from the app has never been tested on a real charger and could stop it working for good, to keep the charger plugged in and the app open, and to type the charger's serial number to confirm; below, an empty serial number field, a Cancel button, and an Install button that is still inactive](docs/screenshots/firmware-install.png) |

| Screen picture | |
|:---:|:---:|
| ![The Screen Picture group: an experimental note, the source set to Picture File, the chosen file Sunset.bmp with a Choose Picture button, Fit set to Crop to Square, a 240 by 240 preview of a sunset over hills as the charger will show it (a 7 kB JPEG), and an Upload to Charger button with the note that it replaces the oldest of the charger's four pictures](docs/screenshots/screen-picture.png) | |

The screenshots come from the app's demo mode (a made-up charger and account); `task app:screenshots` regenerates them.

## Build and run the app

On Fedora Silverblue or any Flatpak system. Nothing gets installed on the host except Flatpaks. From the repository root:

```sh
flatpak install --system flathub org.flatpak.Builder
flatpak run org.flatpak.Builder --system --install-deps-from=flathub --force-clean --repo=repo build-dir flatpak/net.davidstrauss.PowerManager.json
flatpak build-bundle repo power-manager.flatpak net.davidstrauss.PowerManager
flatpak install --user -y --reinstall power-manager.flatpak
flatpak run net.davidstrauss.PowerManager
```

- **This assumes a system-wide Flathub remote,** Silverblue's default. For a per-user Flathub, or if a step fails, see [flatpak/README.md](flatpak/README.md).
- **The first build takes a while:** it downloads the GNOME SDK and Rust and compiles everything. Later builds reuse the cache.

**Using it:**

- Close the Anker app on your phone first. A charger accepts only one Bluetooth connection at a time.
- A charger answers only to the account it's bound to:
  - **Signing in** works with chargers added to your Anker account in the Anker app.
  - **Guest mode** pairs chargers to this computer instead. Pairing needs a Bluetooth reset of the charger (hold its button for 7 s), and it takes the charger away from the Anker phone app.
- **Contact Card** (under Screen Picture on the charger page) makes a lost-and-found picture for the charger's screen: your name, email, and phone number, with a contact (MECARD) QR code that iPhone and Android cameras read to add you as a contact.
- **Run in Background** (under Travel Mode on the charger list) keeps watching for airplane Wi-Fi with the window closed and starts the app at login, after the system asks you. With the window closed it connects to the charger opened last only to apply or end travel mode, then disconnects. Quit from the main menu or with Ctrl+Q.

## Command-line tools

Each tool runs in rootless Podman. Build from the repository root; each tool's README has the full details.

| Tool | What it does | Writes to the charger? |
|---|---|---|
| [`prime-probe`](tools/prime-probe/README.md) | Steps through the Bluetooth handshake and status, printing every frame | No (read-only) |
| [`prime-ctl`](tools/prime-ctl/README.md) | Reads status and changes one setting at a time, reading it back to confirm; `selftest` tries every setting and restores it | Yes |
| [`anker-fw`](tools/anker-fw/README.md) | Signs in to Anker; lists your devices and your account ID; checks for and downloads firmware, verifying checksums | No (it never flashes) |

For example, to get your account ID and then read a charger's status:

```sh
podman build -t localhost/anker-fw -f tools/anker-fw/Containerfile .
podman run --rm -it -v anker-fw-state:/root/.local/state/anker-fw localhost/anker-fw login

podman build -t localhost/prime-ctl -f tools/prime-ctl/Containerfile .
podman run --rm -it --userns=keep-id --security-opt label=disable \
  -v /run/dbus/system_bus_socket:/run/dbus/system_bus_socket -v prime-ctl-state:/state \
  localhost/prime-ctl status <charger MAC> --user-id <account ID>
```

`anker-fw devices` prints each charger's Bluetooth MAC address.

## Development

The repository has a devcontainer ([.devcontainer/](.devcontainer/)) with Fedora 45, Rust, GTK4/libadwaita, and [Task](https://taskfile.dev). Inside it:

| Task | What it does |
|---|---|
| `task test` | Run all workspace tests |
| `task lint` | Clippy (warnings are errors) and the rustfmt check |
| `task app:build` / `task app:run` | Build or run the app from the checkout (needs a display and BlueZ, so run it on a desktop host) |
| `task probe:build`, `task ctl:build`, `task fw:build` | Build the command-line tools |
| `task flatpak:sources` | Regenerate `flatpak/cargo-sources.json`; run it after any dependency change, or the offline Flatpak build fails |

Crates in the workspace:

- `prime-proto`: frames, encryption, and commands;
- `prime-ble`: the shared Bluetooth session;
- `anker-cloud`: Anker account and firmware API;
- `power-manager`: the app;
- `prime-probe`, `prime-ctl`, `anker-fw`: the command-line tools.

Never commit downloaded firmware or phone bug reports. `.gitignore` already excludes them.

## Credits

The protocol work builds on public work by others. [§1 of the protocol doc](docs/protocol/anker-prime.md) lists the projects. No code was copied from them.
