# Roadmap

A GNOME (Rust + GTK4/libadwaita) app, shipped as a Flatpak, that monitors and reconfigures Anker Prime chargers and updates their firmware. It starts with the A2687 (160W Prime Charger), the model the work is tested on.

Development host: Fedora Silverblue. Anything run on the host is a Flatpak or a rootless-Podman container; the instructions never install tools on the host.

## Completed

- **Dev environment:** devcontainer with Fedora 45, Rust, GTK4/libadwaita and Task ([.devcontainer/](../.devcontainer/)).
- **Protocol doc:** the Prime charger protocol written up, with a confidence level per claim ([protocol/anker-prime.md](protocol/anker-prime.md)).
- **`anker-fw`:** Anker sign-in, device list, firmware check and verified download, run in Podman ([tools/anker-fw/](../tools/anker-fw/README.md)).
  - Login and device list verified against a real account.
  - Firmware check and download not yet run against a real account.
- **`prime-proto` + `prime-probe`:** protocol library and a read-only BLE probe ([tools/prime-probe/](../tools/prime-probe/README.md)). Verified on a real A2687 at firmware v1.6.1.0:
  - the handshake;
  - status and the 1 Hz updates;
  - the per-port V/A/W layout under load;
  - the charger refusing any ID except its bound owner's ([protocol doc §12](protocol/anker-prime.md)).
- **`prime-ctl`:** a Podman CLI for testing writes before the app uses them ([tools/prime-ctl/](../tools/prime-ctl/README.md)). `status` and `brightness` are verified on the A2687. `guest-id` and `bind --yes-rebind` are built but untested: the takeover test is deferred.
- **App v1 (Flatpak, `net.davidstrauss.PowerManager`):** built, installed and running on the Silverblue laptop ([flatpak/README.md](../flatpak/README.md)):
  - Anker sign-in with the session in the keyring (the password is never stored);
  - guest mode with a pairing flow (pairing untested);
  - charger list; live per-port V/A/W, total power and firmware version; brightness control;
  - error states, and accessible names on all controls and live values;
  - automatic "This computer" port detection: a passive check, then a CPU load pulse; cached per charger and port; switch in Preferences. Not yet confirmed on hardware.
- **Demo mode and screenshots:** a hidden `--demo` switch (or `POWER_MANAGER_DEMO=1`; `travel` for travel mode on) runs the app against a fake backend: one made-up A2687, a fake account, live readings and a pre-filled 10-minute history. It touches no Bluetooth, keyring, network, NetworkManager or saved settings. `task app:screenshots` uses it to regenerate [screenshots/](screenshots/) headless on Broadway, for the README and the AppStream metainfo.

## Approved

In order:

1. **More A2687 settings** *(built in `5f373da`; port on/off, charging mode, screen-off, orientation and auto-rotate confirmed on hardware; the custom-profile power cap confirmed to hold a port under its limit; the app's new rows not yet opened)*: port on/off, charging mode/protocol (including the power cap travel mode needs), screen-off timeout, screen orientation. Each is tested with `prime-ctl` before the app uses it.
2. **Travel mode** *(built in `e13bf05` and the airplane Wi-Fi commit after it; unit-tested, rendered headless; not yet run against the charger, under NetworkManager in the Flatpak, or on a flight)*: keeps the charger under an airplane outlet's limit. Many in-seat outlets allow about 75 W and cut power when that's exceeded. The charger has no total-power setting, so travel mode sets per-port limits through the custom charging profile (protocol doc §16):
   - **Two settings:** the laptop amount (default 45 W) and the total budget (default 65 W). The laptop amount must be between 15 W and the budget; the budget is at most 160 W.
   - **Laptop port** (the "This Computer" port): gets the laptop amount.
   - **Other ports:** whatever is left (budget minus laptop) is split evenly between the non-laptop ports that are switched on. A port switched off gets 0 W, and the remaining one gets the whole remainder.
   - **Rounding:** each port is either 0 W or 15–140 W. If an even split would put a port under 15 W, the remainder goes to one port: the one in use, or else the lowest-numbered. The total never exceeds the budget.
   - **No laptop port detected:** the whole budget is split between the ports switched on.
   - **Recalculated** when a port is switched on or off, or when the "This Computer" port changes.
   - **Preserves your own custom profile:** the custom profile stored on the charger (status `AB`) is saved before travel mode writes its limits, and restored, along with the previous charging mode, when travel mode ends.
   - **Automatic** when connected to an airplane Wi-Fi SSID, with an Undo notification. The previous settings come back when leaving that network.
   - **Offered** with a notification when an airplane SSID is only visible, once per network per day.
   - **SSID list:** a built-in starter list of 21 major in-flight network names ([airplane-ssids.toml](../crates/power-manager/data/airplane-ssids.toml)), matched ignoring case and punctuation. Generic names such as "Panasonic" only ever offer travel mode. An "Airplane Network" switch marks the current network as an airplane network, or unmarks it.
   - **As built:**
     - the limits are written as the custom profile with mode 2 and confirmed from status (`AA` = 2 and the `AB` watts match), not from the write's ack; a change waits 3 s to settle, and the app gives up after 3 failed writes or 4 writes for the same target;
     - a laptop port that is switched off counts as not detected; with no other port on, the laptop port gets only its own amount;
     - a change of which port is in use does not rewrite the limits;
     - the saved profile is kept on disk (`travel-saved.json`) until it has been restored, so it survives a crash or restart;
     - Wi-Fi is read from NetworkManager over the system bus every 20 s (Flatpak `--system-talk-name=org.freedesktop.NetworkManager`); leaving an airplane network counts after 2 scans without it, and Undo holds until that network is left.
   - **Follow-ups:**
     - the Background portal, so Wi-Fi is checked while the window is closed (today only while the app runs);
     - an editor for the SSID list beyond marking the current network.
3. **Port history** *(built; awaiting a look in the app)*: a short graph of per-port power on the charger page.
4. **Firmware check without sign-in** *(built in `e3b985f`: Anker accepts guest checks but returned empty answers for the A2687; awaiting a guest-versus-signed-in comparison)*: find out whether the Anker app's guest mode gets an anonymous token for update checks. If it does, guest mode gets update checks too.
5. **Firmware updates** *(built in `5d13d3f` and `d8ddd78`, CLI only; untested on hardware)*:
   - check and download through `anker-cloud`; sign-in is required unless item 4 finds a way around it;
   - the BLE transfer from protocol doc §7.4;
   - flash one charger first, behind an explicit warning.
   - **As built:** `prime_proto::ota` (the §7.4 messages and a transfer state machine, unit-tested against a simulated charger) and `prime-ctl ota` ([tools/prime-ctl/](../tools/prime-ctl/README.md#firmware-update-ota-untested-on-hardware)). It takes an `anker-fw download` directory, hashes the images again, checks serial, model and version, and does a dry run unless given `--flash` and the serial number typed at a prompt. Several details of the transfer are guesses (protocol doc §7.7); the open questions are in §7.6.
   - **Next:** a dry run against the charger, then the first flash when Anker offers an update. The app gets a firmware-update UI only after the first successful CLI flash.
6. **Screensaver image upload** *(built in `bc51e51`, `96be92a` and `c5fbd13`, CLI only; untested on hardware)*: `02 1F`/`02 20`/`02 21`, documented publicly (protocol doc §17).
   - **As built:** `prime_proto::screensaver` (the conversion to a 240×240 JPEG with crop or letterbox, the request builders and reply parsers, and an upload state machine with ack pacing, restarts and abort, unit-tested against a simulated charger) and `prime-ctl screensaver` ([tools/prime-ctl/](../tools/prime-ctl/README.md#screensaver-experimental-untested-on-hardware)): `upload` with `--dry-run` and `--preview`, `show`, and `on`/`off` (an unverified `02 22`, behind `--yes`). Every subcommand has its own allowlist, and the probe, the app and the other subcommands refuse all four requests.
   - **Next:** a read-only dry run against the charger, then the first upload. **The app gets a screensaver UI only after a successful CLI test.**
7. **Other Anker Prime models:** A2345 and A91B2 (well decoded in the protocol doc), A1340, then the others once their commands are known.

## Proposed

Nothing pending.
