# prime-ctl

A minimal command-line tool for the Anker **A2687** (160W Prime Charger). On a charger
you own it can:

- `status`: connect, print one decoded status snapshot (firmware, screen settings, charging
  mode, the three USB-C ports and their output switches), disconnect.
- `brightness`: set the screen brightness (0-100), then read the status back and say
  whether status TLV `A9` changed.
- `port C1|C2|C3 on|off`, `charging-mode ai|standard`,
  `screen-timeout 30s|1min|5min|30min|12h`, `orientation up|left|down|right`,
  `auto-rotate on|off`: write one setting, read it back, print a `RESULT` line (§16).
  `port … off` refuses a port that is delivering power unless `--allow-active`.
- `power-cap --c1 W --c2 W --c3 W`: EXPERIMENTAL custom profile with per-port caps; the
  previous charging mode comes back after `--restore-after` seconds (default 10).
- `selftest`: try every new write in turn and restore each; see [Selftest](#selftest).

For the experimental guest mode it also has `guest-id` and `bind` (see
[Guest mode](#guest-mode-experimental) below).

`ota` updates the charger's firmware. It is **untested on hardware**, does a dry run unless
told otherwise, and asks you to type the serial number before it flashes. See
[Firmware update](#firmware-update-ota-untested-on-hardware).

It uses the shared `prime-ble` session (`crates/prime-ble`) and the protocol code in
`crates/prime-proto`. The protocol notes are in
[docs/protocol/anker-prime.md](../../docs/protocol/anker-prime.md); the brightness write is
§13, binding is §14.

## What it will and will not send

Each subcommand has its own hard allowlist, enforced in code
(`crates/prime-ctl/src/safety.rs`, unit-tested). Anything else is refused before it
reaches Bluetooth.

| Subcommand | Frames it can send |
|---|---|
| `status` | the handshake (`00 01`, `00 03`, `00 29`, `00 05`, `00 21`, `00 22`, `00 27`) and `02 00` (read all device info) |
| `brightness` | the same, plus `02 04` (set screen brightness) |
| `port` | the same as `status`, plus `02 07` (port on/off) |
| `charging-mode`, `power-cap` | the same as `status`, plus `02 06` (charging mode) |
| `screen-timeout` | the same as `status`, plus `02 03` (screen-off time) |
| `orientation` | the same as `status`, plus `02 0B` (screen orientation) |
| `auto-rotate` | the same as `status`, plus `02 0D` (automatic rotation) |
| `selftest` | the same as `status`, plus `02 03`, `02 06`, `02 07`, `02 0B` and `02 0D` |
| `bind` (only with `--yes-rebind`) | the handshake, `02 00`, `02 0A` (bind success) and `00 23` (legacy bind) |
| `guest-id` | nothing (no Bluetooth) |
| `ota` (dry run, the default) | the same as `status` |
| `ota --flash`, after you type the serial number | the same as `status`, plus the firmware-update requests `00 89`, `00 2E`, `00 2F`, `00 63` and `00 64` |

No subcommand can send a factory reset, language, port priority or port timers, protocol
management, Wi-Fi or screensaver commands, and only `ota --flash` can send firmware-update
requests (tests check that every other list, `prime-probe`'s included, refuses them). The
tool does not turn the Bluetooth adapter on or off and does not pair at the operating-system
level.

## Before you start

- **Fully close the Anker app on your phone, or switch off Bluetooth on the phone.** The
  charger accepts one BLE connection at a time.
- The charger must be plugged into the wall, and Bluetooth must be on in GNOME Settings.
- You need the **Anker account ID** the charger is bound to: 40 lowercase hex characters.
  `anker-fw login` prints it (`tools/anker-fw/README.md`), or read the `uid` header of the
  Anker app's HTTPS traffic. Any other ID is refused (§12).

## Build (Fedora Silverblue, rootless Podman)

From the repository root:

```sh
podman build -t localhost/prime-ctl -f tools/prime-ctl/Containerfile .
```

## Run

The container talks to the host's BlueZ over the system D-Bus socket, with the same
options as `prime-probe`:

- `-v /run/dbus/system_bus_socket:/run/dbus/system_bus_socket` gives it the system bus,
- `--security-opt label=disable` lets SELinux allow that,
- `--userns=keep-id` makes D-Bus see your own uid,
- `-v prime-ctl-state:/state` keeps the guest ID between runs.

Define an alias once per shell:

```sh
alias prime-ctl='podman run --rm -it --userns=keep-id --security-opt label=disable -v /run/dbus/system_bus_socket:/run/dbus/system_bus_socket -v prime-ctl-state:/state localhost/prime-ctl'
```

Replace `AA:BB:CC:DD:EE:FF` with your charger's address (`prime-probe scan` lists it, and
`anker-fw devices` shows the cloud's `bt_ble_mac`) and `YOUR_ACCOUNT_ID` with your ID.

1. Read the status:

   ```sh
   prime-ctl status AA:BB:CC:DD:EE:FF --user-id YOUR_ACCOUNT_ID
   ```

2. Set the brightness and check that it took (pick a value different from the current
   one, e.g. 40 if it shows 80):

   ```sh
   prime-ctl brightness AA:BB:CC:DD:EE:FF 40 --user-id YOUR_ACCOUNT_ID
   ```

   The last line starts with `RESULT:`. Set it back with the same command and the old
   value.

You can also pass the ID as `-e ANKER_USER_ID=...` to `podman run` instead of
`--user-id`. Add `--verbose` (`-v`) to print every frame (plaintext and wire bytes); please
include that output if something fails.

Exit codes: 0 = done (for `brightness`: `A9` now shows the requested value); 1 = the
charger refused or did not apply it; 2 = Bluetooth/D-Bus setup problem (a hint is
printed).

## Selftest

```sh
prime-ctl selftest AA:BB:CC:DD:EE:FF --user-id YOUR_ACCOUNT_ID
```

It reads the status and prints every status TLV. Then it changes each setting to another
value, reads it back, and puts the original back:

1. screen-off time;
2. orientation (automatic rotation is switched back on afterwards if it was on);
3. automatic rotation;
4. each port that is idle;
5. the charging mode (restored about 3 s later);
6. a custom profile, with mode value 2 (and 4 only if 2 does not apply). The busiest port
   gets at least 100 W, so nothing charging is slowed. The mode is restored right after
   each attempt. Your own stored custom profile (status `AB`) is saved first; afterwards
   it is written back and the mode restored again, so `AB` ends as it was. Leave this
   step out with `--no-power-cap`.

It is safe with a laptop charging from the charger:

- it never switches a port that is delivering power, and it names the busiest one;
- a mode change may make devices renegotiate for a moment.

It stops at the first refusal or unexpected read-back and restores, newest first, whatever
it changed. At the end it prints a table (`STEP WRITE ACK TLV BEFORE AFTER RESULT`), a
`RESULT:` line saying whether `AB` was restored, and a `SELFTEST:` line. Paste everything
from `status before:` down.

## Guest mode (experimental)

Guest mode lets the app and this tool work without an Anker account. We generate our own
ID, shaped like an account ID, and **bind** a charger to it. A charger answers only the ID
it is bound to, so binding to the guest ID means **the Anker phone app is refused
afterwards** until you reset the charger and pair it in the app again. Binding has not
been tested on hardware yet.

1. Show (and on first use create) the saved guest ID:

   ```sh
   prime-ctl guest-id
   ```

2. Reset the charger's Bluetooth: hold its button for about 7 seconds (Anker's FAQ: this
   lets the charger pair with a new phone or account).

3. Bind it to the guest ID. This prints every frame and status, then opens a fresh session
   with the same ID and reads the status to confirm the bind held:

   ```sh
   prime-ctl bind AA:BB:CC:DD:EE:FF --guest --yes-rebind
   ```

   By default it sends `02 0A` (bind success, as the official app does). If that
   does not stick, reset again and try `--method legacy-0023` (or `--method both`);
   `--country` sets A2 of `02 0A` and `--a3` sets A3 of `00 23` (both default to `US`).

4. Afterwards use `--guest` instead of `--user-id`:

   ```sh
   prime-ctl status AA:BB:CC:DD:EE:FF --guest
   prime-ctl brightness AA:BB:CC:DD:EE:FF 40 --guest
   ```

To give the charger back to the Anker app: reset it (hold 7 s) and add it in the app.

## Firmware update (`ota`, untested on hardware)

`ota` sends a firmware image from Anker's cloud to an A2687 over Bluetooth, following
protocol doc §7.4 (what it does is listed in §7.7). **It has never been run against a real
charger**, and the transfer it follows is itself unverified: several details are guesses.

**Risks.** If the charger accepts a bad or incomplete image, it may stop working for good
(a bricked charger), and Anker's warranty may not cover that. Only flash a charger you can
afford to lose. During a flash:

- unplug every device from the charger, but keep the charger itself plugged into the wall;
- keep the Anker app closed and the computer close to the charger;
- don't close the program, suspend the computer or pull the plug until it says it is done.

**Locks.** It refuses unless every one of these holds:

- each image's size and MD5 match Anker's metadata (checked again on every run);
- the download is for the connected charger's serial number, and the image names the A2687;
- the image is newer than the charger's firmware (`--allow-same-or-older` overrides this
  one);
- for `--flash`: you type the charger's serial number at the prompt, in a terminal
  (`podman run -it`), and the charger still reports the same serial and firmware when the
  transfer session opens;
- a download with a module (Wi-Fi/BLE chip) image needs `--include-module` or
  `--skip-module`; the module transfer is even less certain than the MCU's.

The dry run (the default) sends only the handshake and one status read, through the same
read-only allowlist as `status`. It does **not** send the `00 89` condition check, because
nothing shows that it is a pure query. Ctrl-C during a flash stops sending at once; no
abort command is known, so the charger is left to time out (it should keep its old
firmware, but that is unverified as well).

### Steps

From the repository root, with the images built (`podman build` for both `anker-fw` and
`prime-ctl`). Replace `<SN>` with the charger's serial number, `AA:BB:CC:DD:EE:FF` with its
Bluetooth address and `YOUR_ACCOUNT_ID` with your account ID.

1. Sign in, look for an update, and download it into `./firmware/<SN>/`
   (see [tools/anker-fw/README.md](../anker-fw/README.md)):

   ```sh
   mkdir -p firmware
   podman run --rm -it -v anker-fw-state:/root/.local/state/anker-fw -v ./firmware:/firmware:z localhost/anker-fw login
   podman run --rm -it -v anker-fw-state:/root/.local/state/anker-fw -v ./firmware:/firmware:z localhost/anker-fw check <SN>
   podman run --rm -it -v anker-fw-state:/root/.local/state/anker-fw -v ./firmware:/firmware:z localhost/anker-fw download <SN>
   ```

   If `check` lists no package, there is nothing to flash.

2. Dry run. The firmware directory is mounted read-only:

   ```sh
   podman run --rm -it --userns=keep-id --security-opt label=disable \
     -v /run/dbus/system_bus_socket:/run/dbus/system_bus_socket \
     -v prime-ctl-state:/state \
     -v ./firmware/<SN>:/firmware:ro \
     localhost/prime-ctl ota AA:BB:CC:DD:EE:FF --firmware /firmware --user-id YOUR_ACCOUNT_ID
   ```

   It prints the verified images, the charger's status, every check (`OK`, `NOTE`,
   `REFUSED`) and the plan: the packets per image and an estimate of the time (an MCU
   image of 192 KiB is 1 639 packets of 120 bytes, at least 3 min 17 s at the A2687's 120 ms
   per packet). The last line starts with `RESULT:`. Exit code 0 means every check passed.

3. Flash, only if the dry run passed and you accept the risk. Same command plus `--flash`:

   ```sh
   podman run --rm -it --userns=keep-id --security-opt label=disable \
     -v /run/dbus/system_bus_socket:/run/dbus/system_bus_socket \
     -v prime-ctl-state:/state \
     -v ./firmware/<SN>:/firmware:ro \
     localhost/prime-ctl ota AA:BB:CC:DD:EE:FF --firmware /firmware --user-id YOUR_ACCOUNT_ID --flash
   ```

   It runs the checks again, prints the warning and asks for the serial number. Then it
   opens a new session, sends the condition check, the image(s) with progress every 5 %,
   waits for the charger's result and reboot, reconnects, and reads the firmware version.
   Only a changed version counts as success (`RESULT: the charger reports a new version`).

Add `--verbose` to either step to print every frame; please include that output, and the
dry run's, if anything fails or a check says something unexpected.

Exit codes: 0 = done (dry run: every check passed); 1 = refused, failed or cancelled;
2 = file or Bluetooth setup problem.

## What to paste back

- The full output of `status` and `brightness` (the ID is masked).
- If anything fails: the same command with `--verbose`.
- For `bind`: the full output (it is always verbose).
