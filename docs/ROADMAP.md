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

## Approved

In order:

1. **`prime-ctl`** *(built in `5970150`; `status` and `brightness` verified on the A2687; `bind` not yet tested)*: a small Podman CLI for testing writes on hardware before the app uses them.
   - `status`, and `brightness` with read-back to confirm the change;
   - `guest-id`, and `bind --yes-rebind` for pairing a reset charger to a guest ID.
2. **App v1 (Flatpak, `net.davidstrauss.PowerManager`)** *(built in `ff728dc`, `1d22d05`; awaiting the first Flatpak build and run)*:
   - **Anker sign-in:** the session is kept in the keyring; the password is never stored.
   - **Guest mode:** the app's own ID, plus a pairing flow that explains the 7 s Bluetooth reset and that the Anker app will lose access.
   - **Charger list.**
   - **Live per-port V/A/W, total power and firmware version.**
   - **Brightness control.**
   - **Clear error states:** refused, out of range, disconnected.
   - **Accessibility:** accessible names on all controls and live values.
3. **Automatic "This computer" port detection** *(built in `40ae665`; awaiting a hardware test)*:
   - a passive check first (one active port, or one at laptop voltage while on mains power);
   - then a short CPU load pulse matched against the 1 Hz port readings;
   - results cached per charger and port; never run on battery;
   - on by default, with a switch in Preferences.
4. **More A2687 settings:** port on/off, charging mode/protocol (including the power cap travel mode needs), screen-off timeout, screen orientation. Each is tested with `prime-ctl` before the app uses it.
5. **Travel mode:** caps the charger's total output (default 65 W, editable) so airplane outlets don't trip. Many in-seat outlets allow about 75 W and cut power when that's exceeded.
   - **Automatic** when connected to an airplane Wi-Fi SSID, with an Undo notification. The previous settings come back when leaving that network.
   - **Offered** with a notification when an airplane SSID is only visible, once per network per day.
   - **SSID list:** a built-in starter list, editable, plus "Mark this network as an airplane".
   - **Needs:**
     - the power-cap write from item 4;
     - NetworkManager read access (Flatpak `--system-talk-name=org.freedesktop.NetworkManager`);
     - the Background portal.
6. **Port history:** a short graph of per-port power on the charger page.
7. **Firmware check without sign-in:** find out whether the Anker app's guest mode gets an anonymous token for update checks. If it does, guest mode gets update checks too.
8. **Firmware updates:**
   - check and download through `anker-cloud`; sign-in is required unless item 7 finds a way around it;
   - the BLE transfer from protocol doc §7.4;
   - flash one charger first, behind an explicit warning.
9. **Screensaver image upload** (`0x0220`/`0x0221`, documented publicly).
10. **Other Anker Prime models:** A2345 and A91B2 (well decoded in the protocol doc), A1340, then the others once their commands are known.

## Proposed

Nothing pending.
