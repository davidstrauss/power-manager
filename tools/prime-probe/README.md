# prime-probe

A **read-only** command-line probe for the BLE handshake of Anker Prime chargers,
written for the A2687 (160W Prime Charger). It connects, lists the GATT database,
runs the handshake one step at a time, and prints every frame it sends and receives
(raw hex, decrypted payload, decoded TLVs, and status), then a short summary to
paste back.

It is built on the `prime-proto` crate in this repository (`crates/prime-proto`);
the protocol notes are in [docs/protocol/anker-prime.md](../../docs/protocol/anker-prime.md).

## What it will and will not send

The probe can send only these opcodes (`prime-probe allowlist` prints the list). This is
enforced in code, in `crates/prime-probe/src/safety.rs`, so anything else is refused
before it reaches Bluetooth:

| Opcode | Purpose |
|---|---|
| `00 01`, `00 03`, `00 29`, `00 05` | handshake: connect, capability negotiation, basic info, session capability |
| `00 21`, `00 22`, `00 27` | ECDH key exchange, session/time-zone step, identity |
| `00 23` | bind user (sent only with `--try-bind`) |
| `02 00` | read device info (sent only with `--try-status`) |

`02 0A` is deliberately absent: public tools call it a "realtime poll", but the official app sends it as "bind success" (protocol doc §14).

It never sends setting writes, factory reset, OTA, or screensaver commands. It does not
turn the Bluetooth adapter on or off, and it does not pair.

## Before you start

- **Fully close the Anker app on your phone, or switch off Bluetooth on the phone.** The
  charger accepts one BLE connection at a time. While the phone is connected, the charger
  does not advertise and the probe cannot connect.
- The charger must be powered (plugged into the wall).
- Bluetooth must be on in GNOME Settings.

## Build (Fedora Silverblue, rootless Podman)

From the repository root:

```sh
podman build -t localhost/prime-probe -f tools/prime-probe/Containerfile .
```

The build context is the repository root. `.containerignore` keeps downloaded firmware,
`target/`, and `.git` out of the context. The builder downloads crates from
crates.io, so it needs network access.

## Run

The container talks to the host's BlueZ over the system D-Bus socket. Four options matter:

- `-v /run/dbus/system_bus_socket:/run/dbus/system_bus_socket` gives the container the host's system bus.
- `--security-opt label=disable` lets SELinux allow the container to use that socket.
- `--userns=keep-id` runs the probe as your own uid. D-Bus checks that the uid a client
  claims matches the uid the kernel reports for the socket. Without this option, the probe
  claims uid 0 inside the container but appears as your uid outside, and D-Bus rejects it
  with an authentication error.
- `-v prime-probe-state:/state` keeps the random default user ID between runs.

First scan for 10 s:

```sh
podman run --rm -it --userns=keep-id --security-opt label=disable \
  -v /run/dbus/system_bus_socket:/run/dbus/system_bus_socket \
  -v prime-probe-state:/state \
  localhost/prime-probe scan
```

Then probe the charger's address from the scan output:

```sh
podman run --rm -it --userns=keep-id --security-opt label=disable \
  -v /run/dbus/system_bus_socket:/run/dbus/system_bus_socket \
  -v prime-probe-state:/state \
  localhost/prime-probe probe AA:BB:CC:DD:EE:FF --try-status
```

To make this shorter, define an alias:

```sh
alias prime-probe='podman run --rm -it --userns=keep-id --security-opt label=disable -v /run/dbus/system_bus_socket:/run/dbus/system_bus_socket -v prime-probe-state:/state localhost/prime-probe'
```

### The user ID

In `00 27`, the charger expects the **Anker account ID**: 40 lowercase hex characters.
Public work reports that the A2687 streams live data only to a session that sends an
account ID there. The account ID is not stored on the charger. It belongs to your Anker
account.

- By default the probe sends a random 40-hex ID. It generates the ID once, saves it in the
  `prime-probe-state` volume and reuses it on later runs. The probe prints this ID. A run
  with the random ID is still useful: it shows how the charger reacts to an unknown ID.
  One public project reports that any 40-character ID works; another reports that only the
  owner's ID works. Your result settles this for your unit.
- To test with your own account, pass `--user-id <your account id>` or set
  `-e ANKER_USER_ID=...`. One way to find the ID: capture the Anker phone app's HTTPS
  traffic with an on-device proxy app such as ProxyPin, and read the plain `uid` request
  header. The summary block masks the ID (first and last 4 characters).

### Useful options

| Option | Meaning |
|---|---|
| `--scheme auto\|secure\|ecdh\|aes` | `secure` is the A2687 flow: every frame AES-GCM with the fixed key, then ECDH, then a GCM session. `ecdh` is a plaintext handshake, then ECDH and AES-CBC. `aes` is the app's AES V1 scheme. `auto` (the default) tries `secure` first. If the charger does not answer, `auto` falls back to the plaintext handshake and picks a scheme from the negotiation flags. |
| `--stop-after connect\|negotiate\|info\|setcap\|keyx\|session\|auth\|bind\|status` | Stop early. |
| `--try-status` | After the handshake, poll `02 00` and `02 0A`, then listen for pushes (`--listen 10` seconds). |
| `--try-bind` | Also send `00 23` bind. This shows whether the charger refuses with `accountVerifyFailed`. It is off by default because a bind might change which account the charger considers its owner. |
| `--gcm-order nonce-aad\|swapped` | Which buffer is the GCM nonce and which is the AAD. The doc infers this; public work uses `nonce-aad`. |
| `--frag-layout index-total\|total-index` | Nibble order of the fragment marker byte (inferred). |
| `--write-mode command\|request` | GATT write without response (the default) or with response. |
| `--status-function 15\|1`, `--status-body public\|doc` | Frame function byte and body of the status polls. |
| `--timeout 6` | Seconds to wait for each reply. |

Exit codes: 0 means all requested steps ran. 1 means a handshake step failed: the probe
prints the step, the last frames, and the summary. 2 means a Bluetooth or D-Bus setup
problem: the probe prints a hint.

## Optional: capture the Bluetooth traffic

In a second terminal on the host, before you run the probe:

```sh
sudo btmon -w prime.btsnoop
```

`btmon` needs root. Stop it with Ctrl-C after the probe finishes. The probe prints the
ECDH-derived session keys. They are ephemeral and useless after the session ends, but they
let you decrypt this one capture.

## What to paste back

1. The full output of `scan`. The raw manufacturer and service data bytes are unknown so far.
2. The full output of `probe <MAC> --try-status`, or at least everything from
   `===== prime-probe summary` to `===== end of summary =====`. If a step failed,
   include the `---- last frames ----` block too.
3. If the default run fails at `00 27`, or gets no pushes: the same run with
   `--user-id <your account id>`. You can redact the ID; the summary already masks it.
4. Optionally, `--scheme ecdh` and `--try-bind` runs, and `prime.btsnoop`.

## Testing a model other than the A2687

Only the A2687 has been tested. The app lists other Prime models but never connects to
them (protocol doc §2.2). If you own one, these read-only runs give what is missing
(protocol doc §6.1, "What a read-only live view would need"). Never point `prime-ctl` at
another model: it writes, and assumes an A2687.

1. **The advert:** `scan --duration 20`. The `model:` line says what the advert
   identifies; for most models it says "not recognized". The name, service and
   manufacturer-data lines are what is needed to recognize the model.
2. **The first handshake steps:** `probe <MAC> --stop-after info`. This sends connect,
   capability negotiation, and basic info only, and shows whether the charger answers
   the A2687's encrypted handshake or needs the plaintext one (the probe falls back on its
   own with the default `--scheme auto`), and its negotiation flags.
3. **The rest of the handshake and the status (A2345, A91B2 only):**
   `probe <MAC> --try-status --user-id <your account id>`. If the status poll gets no
   answer, try `--status-function 1 --status-body doc` (the A2345 form of §6.1). A reply
   whose `A2` is text is also printed decoded as an A2345/A91B2 status.
4. **A1340 and other models:** stop after the handshake, `probe <MAC> --stop-after auth
   --user-id <your account id>`. Their status requests are not `02 00` (the A1340 uses
   `05 xx`, §6.2), so do not use `--try-status`.

Paste back the full output of each run, as in [What to paste back](#what-to-paste-back),
and say which model it is (the model number is on the label).

## Prior work and credits

This probe follows public work by people who tested real A2687 units. We wrote all of
the code ourselves. Byte sequences from these projects appear only as test vectors and
as protocol facts:

- [LYJW131/anker-prime-ble](https://github.com/LYJW131/anker-prime-ble): A2687 handshake
  order and request bodies, the bare `FE 04` trailer, the `02 0A` poll, the account-ID
  requirement, and the port-record layout. Its `spec/protocol.json` vectors are used in
  `prime-proto` tests. It builds on
  [Hyper-Beast/Anker_Prime_160W_WebBLE](https://github.com/Hyper-Beast/Anker_Prime_160W_WebBLE)
  (`AnkerPrimeWebBle_A2687.js`).
- [HYBG-1126/AnkerLinker](https://github.com/HYBG-1126/AnkerLinker) (PolyForm
  Noncommercial; only facts were used): the same A2687 handshake, the `02 00`/`02 0A`
  polling, and an extra prefix byte on some multi-part reports.
- [djui/ankered](https://github.com/djui/ankered) (MIT): the AES-GCM to AES-CBC fallback,
  and published plaintext negotiation frames of an older A2687 firmware (from
  T-REX-XP/Anker-BLE), which are used as a test vector.
- [jonnytest1/Anker-BLE](https://github.com/jonnytest1/Anker-BLE) (MIT,
  `docs/bluetooth-protocol.md`): the ECDH with AES-128-CBC session (IV = secret[16..32]),
  and the fragment marker nibbles.
