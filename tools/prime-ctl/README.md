# prime-ctl

A minimal command-line tool for the Anker **A2687** (160W Prime Charger). On a charger
you own it can:

- `status`: connect, print one decoded status snapshot (firmware, screen settings, charging
  mode, the three USB-C ports and their output switches), disconnect.
- `brightness`: set the screen brightness (0–100), then read the status back and say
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

`screensaver upload` puts your own picture on the charger's screen. It is **EXPERIMENTAL
and untested on this charger**. Its `--dry-run --preview` converts the picture without
Bluetooth. See [Screensaver](#screensaver-experimental-untested-on-hardware).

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
| `selftest` | the same as `status`, plus `02 03`, `02 06`, `02 07`, `02 0B`, and `02 0D` |
| `bind` (only with `--yes-rebind`) | the handshake, `02 00`, `02 0A` (bind success) and `00 23` (legacy bind) |
| `guest-id` | nothing (no Bluetooth) |
| `ota` (dry run, the default) | the same as `status` |
| `ota --flash`, after you type the serial number | the same as `status`, plus the firmware-update requests `00 89`, `00 2E`, `00 2F`, `00 63`, and `00 64` |
| `screensaver upload --dry-run` without an address | nothing (no Bluetooth) |
| `screensaver upload --dry-run` with an address | the same as `status` |
| `screensaver upload` | the same as `status`, plus `02 1F` (select picture), `02 20` (start transfer) and `02 21` (picture data) |
| `screensaver show` | the same as `status`, plus `02 1F` |
| `screensaver on`, `screensaver off` (only with `--yes`) | the same as `status`, plus `02 22` (screensaver switch, unverified on the A2687) |

No subcommand can send a factory reset, language, port priority or port timers, protocol
management or Wi-Fi commands. Only `ota --flash` can send firmware-update requests, and only
the `screensaver` subcommands can send screensaver requests, each just its own (tests check
that every other list, `prime-probe`'s, and the app's normal ones included, refuses them; the
app's experimental firmware and picture uploads use lists of their own, a subset of
`ota --flash`'s without the module image and the same as `screensaver upload`'s). The
tool does not turn the Bluetooth adapter on or off and does not pair at the operating-system
level.

### Model check

prime-ctl writes only to the A2687, the one model the project's registry
(`prime_proto::models`) marks **Supported**. Right after the handshake, before anything
but the status read is sent, it identifies the charger from what the session knows: the
serial number from the handshake's basic info (`00 29`, the one in the `connected: serial …`
line) and the name the charger advertises. An A2687's serial starts with `AQLD` or `ASHD`.
It prints one line such as:

```
model: A2687 (Anker Prime Charger, 160W), Supported (from its serial number)
```

- `status` and the dry runs (`ota` without `--flash`, `screensaver upload --dry-run`) work
  on any model and print that line, with the model's support level.
- Every other subcommand (the setting writes, `power-cap`, `selftest`, `bind`,
  `ota --flash`, `screensaver upload`/`show`/`on`/`off`) is refused on any other model,
  with nothing sent after the handshake and exit code 1:

  ```
  A2345 (Anker Prime Charger, 250W) is not supported yet: prime-ctl writes only to the A2687. `brightness` was refused; nothing was sent after the handshake.
  ```

- A charger that nothing identifies (`model: unidentified …`) is refused too:

  ```
  the model could not be identified (an A2687's serial number starts with AQLD or ASHD): prime-ctl writes only to the A2687. `brightness` was refused; nothing was sent after the handshake.
  If this is an A2687 that reports an unknown serial prefix, re-run with --assume-a2687.
  ```

**`--assume-a2687`** (on every subcommand that connects) treats an unidentified charger as
an A2687 and prints a warning. Use it only for an A2687 whose serial starts with something
other than `AQLD`/`ASHD`, and please report that prefix so it can be added. It never
overrides a charger identified as another model, nor one whose serial and advertised name
disagree.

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
2. orientation (automatic rotation is switched back on afterward if it was on);
3. automatic rotation;
4. each port that is idle;
5. the charging mode (restored about 3 s later);
6. a custom profile, with mode value 2 (and 4 only if 2 does not apply). The busiest port
   gets at least 100 W, so nothing charging is slowed. The mode is restored right after
   each attempt. Your own stored custom profile (status `AB`) is saved first; afterward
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
afterward** until you reset the charger and pair it in the app again. Binding has not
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

4. Afterward use `--guest` instead of `--user-id`:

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
- don't close the program, suspend the computer, or pull the plug until it says it is done.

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

   It runs the checks again, prints the warning, and asks for the serial number. Then it
   opens a new session, sends the condition check, the image(s) with progress every 5%,
   waits for the charger's result and reboot, reconnects, and reads the firmware version.
   Only a changed version counts as success (`RESULT: the charger reports a new version`).

Add `--verbose` to either step to print every frame; please include that output, and the
dry run's, if anything fails or a check says something unexpected.

Exit codes: 0 = done (dry run: every check passed); 1 = refused, failed, or canceled;
2 = file or Bluetooth setup problem.

## Screensaver (experimental, untested on hardware)

`screensaver upload` turns a picture (PNG, JPEG, GIF, BMP, or WebP) into what the A2687
shows: it applies the EXIF orientation, makes the picture square, scales it to 240x240 and
encodes it as a baseline JPEG. Then it sends that JPEG in 156-byte chunks, following
protocol doc §17. The transfer comes from public implementations, one of them tested on
an A2687 with module firmware v0.0.5.2. **It has not been run against this charger yet.**

- `--fit crop` (the default) keeps the middle square, as the official app does.
  `--fit letterbox` keeps the whole picture and fills the rest with black.
- The charger keeps four pictures. A new one replaces the oldest and nothing else is
  touched. A picture is known by its id (1–65535, by default derived from the CRC) and
  the CRC-32 of the JPEG. `upload` prints both.
- Status TLV `E1` names the picture on screen. It is read before and after, and only a
  changed `E1` showing the new id counts as success.
- The first real upload prints `EXPERIMENTAL` and needs `--yes`. After one upload has
  worked (recorded in `/state`), `--yes` is no longer needed.
- Ctrl-C stops sending at once. No abort command is known, so the charger is left to time
  out and keeps its old picture.

### Steps

From the repository root, with the image built. Put the picture in the current directory
(here `photo.jpg`). Replace `AA:BB:CC:DD:EE:FF` with the charger's address and
`YOUR_ACCOUNT_ID` with your account ID.

1. Convert only, with no Bluetooth. The picture is mounted read-only and the preview is
   written to `./out`:

   ```sh
   mkdir -p out
   podman run --rm -it --userns=keep-id --security-opt label=disable \
     -v ./photo.jpg:/in/photo.jpg:ro \
     -v ./out:/out \
     localhost/prime-ctl screensaver upload /in/photo.jpg --dry-run --preview /out/preview.png
   ```

   Open `out/preview.png`. It is the JPEG that would be sent, decoded again. Check that
   it is upright and the colors are right. Try `--fit letterbox` if the crop cuts off too
   much.

2. Read-only check on the charger (handshake and one status read). It prints the picture
   on screen (`E1`), the module firmware, and the link's MTU:

   ```sh
   podman run --rm -it --userns=keep-id --security-opt label=disable \
     -v /run/dbus/system_bus_socket:/run/dbus/system_bus_socket \
     -v prime-ctl-state:/state \
     -v ./photo.jpg:/in/photo.jpg:ro \
     localhost/prime-ctl screensaver upload /in/photo.jpg AA:BB:CC:DD:EE:FF --user-id YOUR_ACCOUNT_ID --dry-run
   ```

3. Upload. Use the same command without `--dry-run`, plus `--yes`. Add `--verbose` the first
   time:

   ```sh
   podman run --rm -it --userns=keep-id --security-opt label=disable \
     -v /run/dbus/system_bus_socket:/run/dbus/system_bus_socket \
     -v prime-ctl-state:/state \
     -v ./photo.jpg:/in/photo.jpg:ro \
     localhost/prime-ctl screensaver upload /in/photo.jpg AA:BB:CC:DD:EE:FF --user-id YOUR_ACCOUNT_ID --yes --verbose
   ```

   It prints the progress and every ack, then `E1` after the transfer. The last line starts
   with `RESULT:`. A picture of about 10 KB takes a few seconds, most of it the charger
   writing to flash after the last chunk.

4. Show a stored picture again, by the id and CRC that `upload` printed:

   ```sh
   prime-ctl screensaver show AA:BB:CC:DD:EE:FF --id 30174 --crc 5A2F4C56 --user-id YOUR_ACCOUNT_ID
   ```

   If the charger answers `11`, the picture is no longer stored, and you need to upload it
   again.

`screensaver on` / `off` send `02 22`, a command that no public A2687 source uses. They
need `--yes`, print the status TLVs that changed, and say so if nothing changed. Try them
only after an upload has worked.

Exit codes: 0 = done (the new picture is in `E1`; dry run: it converts); 1 = refused,
failed, or not confirmed; 2 = file or Bluetooth setup problem.

## What to paste back

- The full output of `status` and `brightness` (the ID is masked).
- If anything fails: the same command with `--verbose`.
- For `bind`: the full output (it is always verbose).
- For `screensaver upload`: the full output of the read-only check and of the upload with
  `--verbose`, and whether the picture appeared on the screen.
