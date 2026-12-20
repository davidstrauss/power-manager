# Roadmap

A GNOME (Rust + GTK4/libadwaita) app, shipped as a Flatpak, that monitors and reconfigures Anker Prime chargers and updates their firmware. It starts with the A2687 (160W Prime Charger), the model the work is tested on.

Development host: Fedora Silverblue. Anything run on the host is a Flatpak or a rootless-Podman container; the instructions never install tools on the host.

## Completed

Built items. Where something still needs a hardware or real-world check, the entry says so under **To verify**.

- **Dev environment:** devcontainer with Fedora 45, Rust, GTK4/libadwaita and Task ([.devcontainer/](../.devcontainer/)).
- **Protocol doc:** the Prime charger protocol written up, with a confidence level per claim ([protocol/anker-prime.md](protocol/anker-prime.md)).
- **`anker-fw`:** Anker sign-in, device list, firmware check and verified download, run in Podman ([tools/anker-fw/](../tools/anker-fw/README.md)). Login and device list verified against a real account.
  - **To verify:** firmware check and download against a real account.
- **`prime-proto` + `prime-probe`:** protocol library and a read-only BLE probe ([tools/prime-probe/](../tools/prime-probe/README.md)). Verified on a real A2687 at firmware v1.6.1.0: the handshake, status and the 1 Hz updates, the per-port V/A/W layout under load, and the charger refusing any ID except its bound owner's ([protocol doc §12](protocol/anker-prime.md)).
- **`prime-ctl`:** a Podman CLI for testing writes before the app uses them ([tools/prime-ctl/](../tools/prime-ctl/README.md)). `status`, `brightness`, the settings writes, `power-cap` and `selftest` (17 writes, the stored custom profile restored byte for byte) are verified on the A2687.
  - **To verify:** `guest-id` and `bind --yes-rebind` (the takeover test is deferred).
- **App v1 (Flatpak, `net.davidstrauss.PowerManager`):** installed and running on the Silverblue laptop ([flatpak/README.md](../flatpak/README.md)): Anker sign-in with the session in the keyring (the password is never stored); guest mode with a pairing flow; charger list; live per-port V/A/W, total power and firmware version; error states and accessible names; automatic "This computer" port detection (now a stepped load test, below; switch in Preferences).
  - **To verify:** guest pairing.
- **More A2687 settings** (`5f373da`): port on/off, charging mode, screen-off time, orientation, automatic rotation, and the custom profile (per-port power limits). All confirmed on hardware with `prime-ctl`; a 15 W limit held a port at 12.2 W. Drop-down rows carry no subtitle, so their value is never cut off.
  - **To verify:** the rows in the installed app.
- **Travel mode** (`e13bf05`, `c821be0`, `a6efd92`): keeps the charger under an airplane outlet's limit (many allow about 75 W). The charger has no total-power setting, so travel mode writes per-port limits as the custom profile (protocol doc §16):
  - **Settings:** the laptop amount (default 45 W, 15 W up to the budget, at most 140 W) and the total budget (default 65 W, at most 160 W).
  - **Allocation:** the "This Computer" port gets the laptop amount; the rest of the budget is split evenly between the other ports that are switched on. Each port gets 0 W or 15–140 W; a remainder under 15 W per port goes to one port (the one in use, else the lowest-numbered). With no laptop port detected, or the laptop port switched off, the whole budget is split between the ports that are on. Recalculated when a port is switched on or off or the "This Computer" port changes, not when only which port is in use changes.
  - **Your own profile is kept:** the custom profile stored on the charger (status `AB`) is saved to disk (`travel-saved.json`) before travel mode writes, and written back with the previous charging mode when it ends.
  - **Writes** are confirmed from status (`AA` = 2 and the `AB` watts match), not from the ack. A change waits 3 s to settle; the app gives up after 3 failed writes or 4 writes for the same target.
  - **Airplane Wi-Fi** from NetworkManager over the system bus, every 20 s: connecting to a known in-flight network turns travel mode on with Undo; one that's only in range gets an offer, once per network per day. A starter list of 21 network names ([airplane-ssids.toml](../crates/power-manager/data/airplane-ssids.toml)) is matched ignoring case and punctuation, and an "Airplane Network" switch marks or unmarks the current network. Leaving takes 2 scans without the network.
  - Screen-reader announcements go through AT-SPI only: GTK 4.24's fallback context has no announce hook and crashed the app without an accessibility bus.
  - **To verify:** against the charger, under NetworkManager in the Flatpak, and on a flight.
- **Port history** (`f6e8966`): a 10-minute per-port power graph on the charger page, with a spoken summary and a "Show Power History" switch.
  - **To verify:** a look in the installed app.
- **Firmware check without sign-in** (`e3b985f`): guest-mode checks with a server-issued terminal ID. Anker accepts them but returned empty answers for the A2687.
  - **To verify:** a guest versus signed-in comparison, to learn whether guest mode can get update checks.
- **Firmware updates, CLI** (`5d13d3f`, `d8ddd78`): `prime_proto::ota` (the §7.4 messages and a transfer state machine, unit-tested against a simulated charger) and `prime-ctl ota` ([tools/prime-ctl/](../tools/prime-ctl/README.md#firmware-update-ota-untested-on-hardware)). It takes an `anker-fw download` directory, hashes the images again, checks serial, model and version, and only dry-runs unless given `--flash` and the serial typed at a prompt. Several transfer details are guesses (protocol doc §7.7; open questions in §7.6).
  - **To verify:** a dry run against the charger, then the first flash when Anker offers an update.
- **Screensaver upload, CLI** (`bc51e51`, `96be92a`, `c5fbd13`): `prime_proto::screensaver` (240×240 JPEG conversion with crop or letterbox, the `02 1F`/`02 20`/`02 21` messages, and an upload state machine) and `prime-ctl screensaver` ([tools/prime-ctl/](../tools/prime-ctl/README.md#screensaver-experimental-untested-on-hardware)): `upload` with `--dry-run` and `--preview`, `show`, and `on`/`off` (an unverified `02 22`, behind `--yes`). Each subcommand has its own allowlist; the probe, the app's normal lists and the other subcommands refuse all four requests (protocol doc §17).
  - **To verify:** a read-only dry run against the charger, then the first upload.
- **Other Prime models: detection** (`dd22d18`, `feb58e4`, `cc2a60f`): a model registry (`prime_proto::models`, protocol doc §2.2); the app and `prime-probe scan` identify each model from its advert or the account; other models are listed by name as "Not supported yet" and never opened. **An untested model never receives a write**; the backend refuses every write unless the model is Supported.

  | Model | Level | Why |
  |---|---|---|
  | A2687 (160W) | Supported | tested on hardware |
  | A2345 (250W), A91B2 (240W station) | DetectOnly | commands and status decoded (§6.1, `prime_proto::a2345`), but the handshake (§4.1) and advert are unverified; no public capture |
  | A1340 (power bank) | DetectOnly | own service and `05 xx` commands (§6.2), all unverified; recognised from its `0x2215` advert |
  | A120J (160W variant) | DetectOnly | "probably as the A2687" (§2) but untested |
  | A25X7, A1903, A110A/B/G, A1341, A2692/3/7 | DetectOnly | wire format unknown (§6.3) |

  - **Known limit:** an A2687 seen only nearby is recognised by its serial prefix (`AQLD`, `ASHD` so far); one advertising another prefix or the generic name `Charging` shows as "model not recognised" and cannot be paired in guest mode. Signed in, the account names its model.
  - Testers with another model: see [`prime-probe`](../tools/prime-probe/README.md#testing-a-model-other-than-the-a2687) (read-only).
- **Travel mode in the background** (`4c94f7a`): a "Run in Background" preference (off by default) asks the Background portal for permission and autostart (`--background` starts hidden). With it granted, closing the window keeps the app and the Wi-Fi watcher running; travel mode changes connect to the last-opened charger, apply, confirm and disconnect, so no 1 Hz session stays open. Desktop notifications report changes, offers (with "Turn On") and failures. A refusal or a missing portal is shown in the row, and closing then quits as before. "Quit" is in the main menu.
  - **To verify:** the portal on a real GNOME session (the permission dialog, the autostart entry), the notifications, and the hidden connect, apply and disconnect over Bluetooth.
- **Airplane network editor** (`2e34e12`): "Airplane Networks…" in the Travel Mode group and on the charger list. Built-in names can be switched off; your own names can be added, edited and removed, each turning travel mode on or only offering it. Your entry wins over a built-in one with the same name; the "Airplane Network" switch adds or removes one of your entries. Older saved marks load as your own entries.
- **`prime-ctl` model check** (`97950a6`, `6466a02`): after the handshake, the model is identified from the serial number (basic info) and the advertised name through the registry. Anything that changes the charger (writes, bind, flash, screensaver) is refused unless the model is Supported; read-only commands and dry runs work on any model. `--assume-a2687` covers an A2687 with an unknown serial prefix and never overrides another identified model.
- **"This Computer" from a stepped load test** (`11d47d6`, `672e6bc`): the port is labelled only from a test, never guessed, and never on battery.
  - **Power first:** sysfs `power_supply` is read every second; without an AC/USB supply online or a battery charging, full or not charging, no port is shown, no test runs and the cached port for that charger is dropped. Plugging back in checks again.
  - **The test:** 3 s of baseline, then the processor busy for 2 s and resting for 3 s, three times. Each port's watts are compared with the load as it really ran: confidence = correlation × rise (full at 5 W) × steps risen out of 3; a step counts when it beats the idle around it by 2.5 W or twice the noise. A port is labelled at 80% or more if no other port reaches 50%; two ports changing retries once. Below that it says "Not detected" with the best match ("C2, 41%: too weak to tell").
  - **Shown live:** a banner with Cancel (fans may spin up), a chart of each port's change against the busy steps with live match scores, the result kept for 30 s under Details, and a "Don't Do This Automatically" row. The port card reads "This Computer · 96% match" with what it rests on and when, and "Check Again" re-runs it. Automatic tests run at most every 3 minutes, only with the window visible, and not below 20% battery; a cancel stops them until asked.
  - **To verify:** the thresholds against the real laptop on the A2687 (rise, noise, fan and turbo lag), the T16's sysfs battery status and AC supply in the Flatpak, and that the load is enough on a busy or throttled machine.
- **Firmware updates in the app, experimental** (`89af15c`, `b2163d8`): a Firmware group on the charger page with the installed version and "Check for Updates" (signed in; in guest mode it says Anker's guest answers are empty). An offer shows its version, size and release notes; "Download" saves it under the app's data directory and verifies size and MD5. "Install Update…" asks for confirmation (experimental, untested, could make the charger unusable, keep it plugged in and the app open), and Install stays inactive until the charger's serial number is typed. The checks, the manifest and the transfer driver are `prime-ctl ota`'s, moved into the shared `prime-update` crate. The app refuses unless the model is Supported, the image names the A2687 and is newer, with no override. It flashes only the MCU image, on a session of its own whose allowlist (status, `00 89`, `00 63`, `00 64`) exists only for the confirmed transfer; the normal lists refuse every update request (tested). During the transfer: progress with the time left, Cancel with what it does, other writes, travel mode and the load test blocked, and the window kept open and the session from suspending. Afterwards it reconnects and reports success only if the reported version changed.
  - **To verify:** the first real flash from the app.
- **Screen picture upload in the app, experimental** (`b62977e`): a Screen Picture group: "Choose Picture…" (the file chooser portal), crop or letterbox, a live 240×240 preview of the JPEG that will be sent (the same conversion as `prime-ctl`), and "Upload to Charger" with progress and Cancel. The upload has its own session and allowlist (status, `02 1F`, `02 20`, `02 21`; never the unverified `02 22`), uses the shared driver, then reads `E1` back (selecting the picture once if needed) and reports success only when it shows the new picture.
  - **To verify:** the first real upload from the app.
- **Demo mode and screenshots:** a hidden `--demo` switch (or `POWER_MANAGER_DEMO=1`; `travel` for travel mode on, `detect` for a load test that finds C1) runs the app against a fake backend: one made-up A2687, a fake account, live readings, a pre-filled history, and a simulated firmware update and picture upload, touching no Bluetooth, keyring, network, NetworkManager or saved settings. `task app:screenshots` regenerates [screenshots/](screenshots/) headless, for the README and the AppStream metainfo.

## Approved

Approved and not built yet. The item waits on a tester with another model.

1. **Read-only live view for another model,** for the first one whose handshake and status a tester captures. Blocked until someone with another model runs `prime-probe`.

## Proposed

Nothing pending.
