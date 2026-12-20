# Anker Prime chargers: BLE protocol and Anker cloud API

This document describes the BLE protocol of Anker's Prime chargers and the parts of Anker's cloud API used for them: account and guest authentication and firmware updates. It contains no vendor code beyond a few short constants.

We call the frame format of §5 the **ZX** format; its frames start with the magic `FF 09`.

Confidence tags used throughout:

| Tag | Meaning |
|---|---|
| **Verified** | tested on hardware, or live against Anker's servers |
| **Public** | stated by a public source cited here (§1) |
| **Unverified** | everything else |

---

## 1. Public sources

Several public projects drive a real A2687. We read them for facts only and wrote our own code (`crates/prime-proto`, `tools/prime-probe`). §11 lists what they confirm and correct.

- [LYJW131/anker-prime-ble](https://github.com/LYJW131/anker-prime-ble) (`NOTES.md`, `docs/charger.md`, `docs/screensaver.md`, `spec/protocol.json`). It builds on Hyper-Beast's `AnkerPrimeWebBle_A2687.js`.
- [Hyper-Beast/Anker_Prime_160W_WebBLE](https://github.com/Hyper-Beast/Anker_Prime_160W_WebBLE) (`AnkerPrimeWebBle_A2687.js` and a findings document listing Anker's official command enum).
- [HYBG-1126/AnkerLinker](https://github.com/HYBG-1126/AnkerLinker) (Go).
- [djui/ankered](https://github.com/djui/ankered) (Swift, MIT; also the screensaver upload, with test vectors, §17).
- [jonnytest1/Anker-BLE](https://github.com/jonnytest1/Anker-BLE) (`docs/bluetooth-protocol.md`, MIT).
- [silviot/anker-bt-charger-webui](https://github.com/silviot/anker-bt-charger-webui) (settings tested on hardware, read back from status; screensaver upload, §17).
- [qzz0518/Charker](https://github.com/qzz0518/Charker) (MIT), which djui credits as a cross-check for the screensaver arithmetic.
- didim99's A2687 tool (MIT; marks its tested settings VERIFIED).
- [thomluther/anker-solix-api](https://github.com/thomluther/anker-solix-api) (MIT): Anker cloud login encryption and endpoints.
- Anker's public FAQ and product manuals (e.g. the 7 s reset button hold), and its product pages for the port lists of §2.1: [A2345](https://www.anker.com/products/a2345-anker-prime-charger-250w-6-ports-ganprime), [A91B2](https://www.anker.com/products/a91b2-anker-prime-charging-station-240w-8-in-1), [A1340](https://www.anker.com/products/a1340-250w-power-bank).
- jonnytest1's `docs/bluetooth-devices.md` (same repository as above): an A2687 advert, serial hints, and the model short codes (§2.1).

Licenses: Hyper-Beast, LYJW131, and silviot have no license file and AnkerLinker is PolyForm Noncommercial, so we took facts only and wrote our own code. djui/ankered, jonnytest1, didim99, and anker-solix-api are MIT.

---

## 2. Prime model list

Each row gives the model's code, name, the advertised service, and GATT UUIDs. The "short code" is a `B4xx` code associated with each model; its role (possibly in advertising, or in the A1903's bound-device list) is unknown.

| PN | Name | Short code | Frame format | GATT service / write / notify | Conf. |
|---|---|---|---|---|---|
| A2345 | 250W Prime Charger | B402 | ZX, opcodes §6.1 | `8c850001/2/3-0302-41c5-b46e-cf057c562025`, adv service `0000FF09` | Unverified |
| A91B2 | 240W Charging Station | B401 | ZX, opcodes §6.1 | same 8c85… set, `FF09` | Unverified |
| A1340 | Prime Power Bank (27650, 250W) | — | ZX, opcodes §6.2 | `22150001/2/3-4002-81c5-b46e-cf057c562025`, adv `00002215` | Unverified |
| A2687 | 160W Prime Charger | B405 | ZX, opcodes §13, §16 | 8c85… set | **Verified** (A2687 v1.6.1.0, December 20, 2026) |
| A120J | 160W Prime Charger (variant) | — | probably as A2687 | 8c85… set, `FF09` | Unverified |
| A25X7 | Anker Wireless Charger (Prime 3-in-1) | B408 | ZX at least for firmware update (§7.1) | 8c85… set, `FF09` | Unverified |
| A1903 | 150W Charging Base (dock for A110x) | B407 | unknown | unknown | Unverified |
| A110A | 26K Prime Power Bank | B404 | unknown | unknown | Unverified |
| A110B / A110G | 20K Prime Power Bank | B406 / B40A | unknown | unknown | Unverified |
| A1341 | Prime power bank variant | B403 | unknown | unknown | Unverified |
| A2692 / A2693 / A2697 | newer chargers (A2697 "Charger 140W") | B409 = A2692 | unknown | unknown | Unverified |
| A120D, A1504, A110W/Y, A1113/A1115, A121D | other chargers / power banks (not Prime-branded) | — | unknown | unknown | Unverified |

For the models marked "unknown", only Anker's semantic setting names are known (§6.3). The A2687 belongs to the same group and has been verified to use ZX frames, so the others probably do too.

No protocol information is known for A2343 and A9128.

The chargers report the USB VID/PID of the phone or laptop plugged into a port (A2345 status `BD`, A2687 status `B4`), e.g. `291A:110A` = 26K Prime power bank, Apple `05AC:*`. These are not BLE identifiers.

### 2.1 Ports and advert names (public sources)

| PN | Output ports | Source | Conf. |
|---|---|---|---|
| A2687 | USB-C C1, C2, C3 | §12 | **Verified** |
| A2345 | 4 × USB-C (C1 up to 140 W, C2–C4 up to 100 W), 2 × USB-A | Anker's product page "Anker Prime Charger (250W, 6 Ports, GaNPrime)" | Public |
| A91B2 | 4 × USB-C (up to 140 W each), 2 × USB-A, 2 switched AC outlets | Anker's product page "Anker Prime Charging Station (8-in-1, 240W)" | Public |
| A1340 | 2 × USB-C, 1 × USB-A (plus a pogo-pin input) | Anker's product page "Anker Prime Power Bank (27K, 250W)" | Public |

So the six port records of the A2345 status (§6.1, `A4`–`A9`) are presumably C1–C4, A1, A2, and the A91B2's six records its USB ports (its AC outlets are switched separately). The A1340's four records (§6.2) do not match its three outputs one-to-one; perhaps the fourth is the pogo-pin input. (Unverified)

**Advert names.** Only the A2687's are known:

- Our A2687 advertises its serial number, `AQLDJW…` (§12; **Verified**).
- jonnytest1's `docs/bluetooth-devices.md` reports an A2687 with serial `ASHDJVV…` advertising the name `Charging`, and its integration maps serials starting `ASHD` to the A2687. djui/ankered matches the advert name `charging` or the prefix `ashdjw`. (Public)
- So an A2687's advert name is either its serial (prefix `AQLD` or `ASHD` so far) or the generic `Charging`. The basic-info reply of our charger also carries `A2 = "Charging"` (§12), so `Charging` is probably a family name rather than a model name.
- **`0xFF09` is not specific to the Prime chargers.** jonnytest1's `docs/bluetooth-protocol.md` lists the `FF09`/ZX stack as shared by Anker's portable power stations and home batteries as well as the Prime chargers. An `0xFF09` advert alone therefore says "an Anker ZX device", not "an A2687". (Public)
- The jonnytest1 docs also pair the short codes of the table above with models (B401 = A91B2, B402 = A2345, B403 = A1341, B404 = A110A, B405 = A2687, B406 = A110B, B407 = A1903, B408 = A25X7, B409 = A2692, B40A = A110G) and name the A110A "Prime Power Bank (26K, 300W)", the A110B "(20K, 220W)" and the A1903 "Prime Charging Base (150W, 3 Ports)". (Public)

No public source gives the advert name or manufacturer data of an A2345, A91B2, A1340, A120J, or A25X7.

### 2.2 How this project identifies and supports each model

`prime_proto::models` holds the table above as a registry: model code, name, ports, GATT service (§3), handshake (§4), command set (§6) and a support level. An untested model never receives a write:

| Level | Meaning | Models |
|---|---|---|
| Supported | status and the setting writes, tested on hardware | A2687 |
| ReadOnlyUntested | the handshake and the status read only, labeled "Untested model: read only" | none: no other model's handshake is documented with enough confidence |
| DetectOnly | listed with its name, never connected to | every other model |

A device is identified from its advert (`identify_advert`): a known serial prefix with `0xFF09` (A2687: `AQLD`, `ASHD`), or `0x2215` alone (A1340, the only model known to use it). Anything else advertising `0xFF09`, including an A2687 that advertises `Charging`, is "model not recognized" and is not connected to; a charger in the user's Anker account is identified by the model code the account's device list gives instead.

---

## 3. Transport: BLE GATT

| Item | Finding | Conf. |
|---|---|---|
| Physical link | BLE only for local control. Wi-Fi/MQTT exists for other product lines, and the A2345 has Wi-Fi provisioning opcodes `0x23`–`0x25` (Wi-Fi scan and connect, for CN Wi-Fi variants), but the Prime chargers are driven over BLE. | Unverified |
| Service / characteristics | A2345, A91B2, A2687, A120J, A25X7: service `8C850001-0302-41C5-B46E-CF057C562025`, write `…0002…`, notify `…0003…`. A1340: service `22150001-4002-81C5-B46E-CF057C562025`, write `…0002…`, notify `…0003…`. | **Verified** for A2687 (§12); Unverified for the rest |
| Advertising | Scanning filters on a 16-bit service UUID: `0xFF09` (8c85 family) or `0x2215` (A1340). The advertised name of an A2687 is its serial number (`AQLDJW…`). The manufacturer-data layout is unknown. | Unverified (filter); **Verified** (A2687 name) |
| Writes / notifications | The packet is written to the write characteristic; responses arrive as notifications on `…0003`. The A2687 accepts write-without-response. | **Verified** (A2687) |
| MTU | An A2687 gave ATT MTU 295 and reported MTU 297 in capability-negotiation TLV `A2` (`29 01`). Packets longer than the MTU are fragmented (§5.4). | **Verified** (A2687, values); Unverified (fragmenting) |

---

## 4. Session setup: handshake and encryption

There are three key schemes: **AES V1**, **ECDH**, and **Secure ECDH**. Current A2687 firmware uses Secure ECDH (§12).

### 4.1 Handshake opcodes and payloads

All handshake payloads are a simple TLV list: tag (auto-incrementing from `0xA1`), length (1 byte), value. Note that **no type byte** is added here, unlike the normal command TLVs in §5.2.
`timestamp` = u32 LE Unix seconds. `userId` = UTF-8 of the account ID: the Anker user ID when logged in, otherwise the terminal ID (§15).

The table gives the A2345-family bodies. **The A2687 bodies differ**; see §11 and §12 for the verified ones.

| Step | Opcode (2 bytes) | Request payload | Encrypted? | Response (TLVs) | Conf. |
|---|---|---|---|---|---|
| connect | `00 01` | A1 = timestamp; A2 = userId (empty if a device flag is clear) | no | ack | Unverified |
| capability negotiation | `00 03` | A1 = timestamp, A2 = userId, A3 = `20`, A4 = `00 F0` | no | A2 = device MTU; A3, A5, A6 = flags (bit 6 = "secure model", §4.2) | Unverified |
| get basic info | `00 29` | A1 = timestamp, A2 = userId | no | A4 = serial number, A5 = BLE MAC | Unverified (A2687 reply **Verified**, §12) |
| set capability | `00 05` | A1..A4 as in negotiation, then A5 = authentication type, optional A6 | no (Unverified) | ack | Unverified |
| get public key (ECDH variants) | `00 21` | A1 = 64-byte client public key (X‖Y, the `04` prefix stripped) | no | A1 = device public key (64 bytes; prepend `04` to use it) | **Verified** (A2687, encrypted under the fixed key) |
| get AES key (AES V1) | `00 22` | A1 = timestamp, A2 = userId, A3 = a stored string (timezone?), A5 = UTF-8 timezone "GMT…" | **yes** | A1 = new session AES key | Unverified (A2687 differs, §11) |
| identity / user secure auth | `00 27` | A1 = timestamp, A2 = userId | yes (GCM when secure) | status | **Verified** (A2687) |
| bind user | `00 23` | A1 = timestamp, A2 = userId, A3 = UTF-8 string (region or user name?) | yes | status | Unverified |
| get all device info | `02 00` | normal command TLV `F0: 01 00 00 00` | yes | full status (§6) | Unverified (A2687 body differs, §11) |

### 4.2 Choosing the scheme

The negotiation reply decides the scheme:

- **Secure ECDH** if the device reports the secure-model bit (bit 6, `0x40`, of negotiation TLV `A6`, or of `A3` on models flagged secure) or Anker's product config says so.
- otherwise **ECDH** if bit 6 of `A3` (the encryption type) is set.
- otherwise **AES V1**.

The `A5` value is stored separately. Anker's cloud product config can name the scheme per model (field `model`); when it has no entry (-1), the device's flags decide. (Unverified)

An A2687 replied `A3 = 0x44` (bit 6 set), `A4 = 01`, `A5 = 02`, no `A6`, and uses Secure ECDH. (**Verified**, §12)

### 4.3 The three key schemes

**AES V1:**

1. Run connect, negotiation, basic info, and set capability.
2. Initial key = the first 16 UTF-8 bytes of `userId`. IV = the first 16 bytes of the device serial number (from TLV A4).
3. `00 22` get AES key: the device returns the session key in A1, which replaces the initial key. The IV stays the serial number.
4. Bind user (`00 23`), then get all info (`02 00`).

Cipher: AES-128-CBC with PKCS7 padding, 16-byte IV. **(Unverified)**

**ECDH:**

1. Run basic info and set capability.
2. The client generates a P-256 (prime256v1) key pair.
3. `00 21` exchanges public keys.
4. shared = ECDH x-coordinate (32 bytes). **AES key = shared[0..16)**; **IV = shared[16..32)**. No KDF.
5. Identity check (`00 27`), bind (`00 23`), get all info.

Cipher AES-128-CBC/PKCS7. **(Public: jonnytest1, djui/ankered)**

**Secure ECDH:**

1. Before any exchange the session uses a **fixed** AES key and 12-byte nonce:
   - key `B8 FF 74 22 95 5D 4E B6 D5 54 A2 C4 70 28 05 59`
   - nonce `6B A3 E3 F2 F3 A6 0F 29 71 CE 5D 1F`
2. Then the same ECDH exchange as above. Key = shared[0..16), **nonce = shared[16..28)**.
3. User secure authentication (`00 27`).

Cipher **AES-128-GCM**, 128-bit tag, with a **fixed 16-byte AAD** `33 22 11 00 77 66 55 44 BB AA 99 88 FF EE DD CC`. The ciphertext is followed by the tag. **(Verified on A2687 v1.6.1.0, December 20, 2026; Public: LYJW131, djui/ankered)**

### 4.4 Does talking to the device need Anker's cloud?

**No secret from Anker's cloud is used in any of the three handshakes.**

- AES V1 is keyed with the user-ID string itself plus the device's own serial number. The device then hands out the session key. (Unverified)
- ECDH is anonymous ECDH; Secure ECDH adds a fixed key, nonce, and AAD. (**Verified**, A2687)
- The cloud can optionally *select* the scheme (§4.2).

**But** the device refuses users other than its owner. Status codes (the first byte of a reply payload):

| Code | Meaning | Conf. |
|---|---|---|
| `0x00` | success | **Verified** |
| `0x01`–`0x06` | other errors, including `0x02` account verification failed and `0x03` timestamp verification failed | Unverified |
| `0x04` | parameter error | Public (jonnytest1); **Verified** as returned for a custom-profile write that applied anyway (§16) |
| `0x09` | authentication needed | **Verified** (non-owner ID at `00 27`, §12) |
| `0x0A` | wrong password, authentication failed | Unverified |
| `0x0B` | password retry count exceeded | Unverified |
| `0x21`–`0x25` | Wi-Fi | Unverified |
| `0x71` | CRC-32 error | Unverified |
| `0x72` | firmware error | Unverified |

Anything else is unknown.

A charger bound to an Anker account refuses a different `userId` at `00 27` (**Verified**, §12). Workarounds:

- reuse the owner's account ID (it is visible in the Anker account API);
- factory-reset the device first and bind it to a new ID (§14; untested).

The timestamp is probably checked against the device clock. (Unverified)

---

## 5. Packet framing

**All multi-byte integers are little-endian.** (**Verified**)

### 5.1 Outer frame

```
offset  size  value
0       2     FF 09                      magic
2       2     total length L, u16 LE     (= payload_len + 10, includes header and checksum)
4       1     03                         (protocol version?)
5       1     00                         (A2687 replies and pushes send 01, §12)
6       1     function byte              (default 1; OTA uses 15 for A2345/A2687-family
                                         devices and 17 for A1340; A2687 post-handshake 0x0F, §11)
7       2     opcode  [group, id]        group |= 0x40 when the payload is encrypted
9       n     payload                    (encrypted if a session key is set)
9+n     1     XOR of bytes 0 .. 8+n
```

Magic, length, checksum, and encrypted flag: **Verified** (A2687). Byte 4–6 meanings: Unverified.

The bits of the opcode's first byte:

| Bit | Meaning | Conf. |
|---|---|---|
| `0x40` | encrypted | **Verified** |
| `0x80` | fragment | Unverified |
| `0x08` | response: requests `02 xx` are answered with `0A xx` | **Verified** (A2687) |

Device pushes use group `03` (A2345/A91B2/A2687) or `05` (A1340).

Encryption covers only the payload: AES-CBC, or AES-GCM in the secure scheme. Keys are per device (BLE MAC).

### 5.2 Payload TLV for normal commands

```
A1 01 21                       header TLV (0x21 for BLE, 0x22 otherwise?)
for tag in sorted(valueMap):   tag, len, type, value...
                                len  = len(value) + 1   (2-byte LE for long values > 0x78)
                                type = 1 (1 byte), 2 (2 bytes), 3 (4 bytes), 4 (other/bytes)
FE 05 03 <u32 LE unix time>    trailer timestamp TLV
```

If the command has a raw byte payload instead of a map, it is sent as the single TLV `A2 <len+1> <type> <bytes>`. (Unverified)

The A2687 uses a bare, untyped trailer `FE 04 <u32 LE>` instead (§11; **Verified**).

Responses use the same frame. The payload starts with a status byte (§4.4), followed by TLVs. (**Verified**, A2687)

### 5.3 Pseudocode

```text
fn build(opcode: [u8;2], tlvs: &[(u8, Vec<u8>)], fn_type=1, key: Option<Session>) -> Vec<u8> {
    let mut p = vec![0xA1, 0x01, 0x21];
    for (t, v) in sorted(tlvs) { p += [t, v.len()+1, type_of(v.len())] + v }
    p += [0xFE, 0x05, 0x03] + le32(now_unix());
    let (op0, p) = match key { Some(k) => (opcode[0] | 0x40, k.encrypt(p)), None => (opcode[0], p) };
    let mut f = vec![0xFF, 0x09] + le16(p.len() + 10) + [0x03, 0x00, fn_type, op0, opcode[1]] + p;
    f.push(f.iter().fold(0, |a, b| a ^ b));
    f
}
```

### 5.4 Fragmentation

When a frame is longer than the negotiated MTU, it is split into chunks. Each chunk is sent as a frame with:

- the original 9-byte header (with its length rewritten);
- opcode byte 7 with its high bit toggled (`0x80`);
- one extra byte, `(index<<4) | total`, where index is 1-based;
- then the chunk and a fresh XOR checksum.

The receiver reassembles the chunks and must cope with several packets arriving in one notification. **(Unverified; the extra byte is also reported by AnkerLinker and jonnytest1, §11)**

---

## 6. Command set

### 6.1 A2345 (250W Prime Charger) and A91B2 (240W Charging Station): ZX opcodes `02 xx`

Port index: 0 = C1, 1 = C2, 2 = C3, 3 = C4, 4 = USB-A. Everything in this subsection is **Unverified**.

| Opcode | Function | Request TLVs |
|---|---|---|
| 02 00 | get all device info | `F0: 01 00 00 00` |
| 02 01 | factory reset | — |
| 02 02 | get screensaver / theme | — |
| 02 03 | screen timeout | A2 = [u8 index] (likely 0 = 30 s, 1 = 1 min, 2 = 5 min, 3 = 30 min …) |
| 02 04 | screen brightness | A2 = [u8] |
| 02 05 | screensaver switch + theme | A2 = [on], A3 = [theme], optional A4 = u32 theme id, A5/A6 = u32, A7/A8 = UTF-8 URLs |
| 02 06 | charging mode | A2 = [mode]. For custom mode 5: A3 = 7 bytes (custom power settings), A4 = 12 bytes (4 × 3-byte per-port protocol masks) |
| 02 07 | port output on/off | A2 = [port], A3 = [on] |
| 02 08 | port timed task | A2 = [port], A3 = [task 0 = on-schedule / 1 = off-schedule], A4 = 4 bytes (enable, hour, minute, weekday mask?) |
| 02 09 | port countdown | A2 = [port], A3 = [enable, u32 LE seconds] |
| 02 0A | bind success | A2 = UTF-8 region, A3 = UTF-8 userId |
| 02 0B | heartbeat (keeps live `03 03` port pushes flowing) | — |
| 02 0C | port priority | A2 = [bitmask: C1..C4] |
| 02 0E | button rotation | A2 = [u8] |
| 02 0F | holiday screensaver | A2 = [on] |
| 02 10 | 12/24 h clock | A2 = [u8] |
| 02 11 | custom charge mode switch | A2 = [on] |
| 02 13 | clock display window | A2 = [sh, sm, eh, em, flag] |
| 02 14 | compatibility mode (A2345); AC light mode (A91B2) | A2 = [!on] (A2345 inverted) |
| 02 15 | UFCS switch | A2 = [on] |
| 02 1D | protocol management | A2 = byte list (content unknown) |
| 02 20 / 02 21 | custom screensaver upload: start / data | 20: A2 = type, A3–A5 = u32 sizes and CRC, A6 = `0A`, A7/A8 = u16 counts. 21: A2 = u16 packet no., A3 = chunk. For the A2687 see §17 |
| 02 22 | custom screensaver switch | A2 = [on] |
| 02 23 | connected-device identification switch | A2 = [!on] |

Status:

- **All-info response `0A 00`** (A2345; A91B2 is similar with 6 AC/DC ports):
  - A2 = firmware version string;
  - A3 = error code;
  - A4–A9 = 6 port records;
  - AA–AE = per-port control records (switch, two timed tasks, countdown, priority);
  - AF = theme; B0 = screen timeout; B1 = charging mode; B2 = upgrading flag; B3 = brightness; B6 = firmware version code;
  - **B7 = capability bitmask** (0x1 custom mode, 0x2 clock, 0x10 per-port protocol, 0x20 compatibility, 0x100 UFCS, 0x200 device identification);
  - B8–BF = feature values; BD = identified device per C port (VID/PID);
  - FE = device time.
- **Port record (7–10 bytes):**

  | Bytes | Content |
  |---|---|
  | 0 | active |
  | 1–2 | u16 LE ×0.001 (V, so mV) |
  | 3–4 | u16 LE ×0.001 (A, so mA) |
  | 5–6 | u16 LE ×0.01 W |
  | 7–9 | unknown (protocol?) |

  The A2687 uses the same scaling, behind a type byte (§12, **Verified**).
- **Pushes `03 xx`:**
  - `03 01` version
  - `03 02` port switch
  - **`03 03` live data for all ports**
  - `03 04` error
  - `03 06` OTA progress
  - `03 07` countdown
  - `03 08` timed task
  - `03 09` / `03 0A` timeout / brightness
  - `03 0D` charging mode
  - `03 0F` port priority
  - `03 10` button rotation
  - `03 11` theme download

**How much of this is public.** None of §6.1 comes from a capture of an A2345 or A91B2: the public projects of §1 all drive A2687s. The A2687 confirms the frame, the `02 xx`/`0A xx` pairing, the port-record scaling, and several opcodes that both families share (`02 04` brightness, `02 07` port switch, the screensaver transfer), but not the A2345 status TLVs, the A2345 handshake bodies (§4.1) or which key scheme these models use.

**Decoded, not used (`prime_proto::a2345`).** The all-info TLVs above are decoded by pure, unit-tested functions: firmware text `A2`, error `A3`, the six port records `A4`–`A9` (with or without the type byte, 7–10 bytes), the control records `AA`–`AE` kept raw, `AF`–`B3`, `B6`, the `B7` capabilities, `BD` as VID/PID pairs (layout borrowed from the A2687's `B4`) and `FE`. `prime-probe` prints this decoding when a status reply carries a text `A2`. The app never connects to these models; to look at one, use the read-only `prime-probe` (never `prime-ctl`, which writes and assumes an A2687).

**What a read-only live view would need** (so these models stay DetectOnly until a capture exists):

1. The advert: name or manufacturer data that tells an A2345/A91B2 from an A2687 and from other `0xFF09` devices.
2. The handshake actually used: whether the charger answers the A2687's fixed-key GCM frames or the plaintext §4.1 flow, the negotiation flags (§4.2), and the request bodies it accepts.
3. Whether `00 27` (identity) or `00 23` (bind) is needed before status, and with which ID.
4. The status request: function byte (1 or 0x0F), body (`F0: 01 00 00 00` + `FE 05 03`, or the A2687's `A1 01 21` + `FE 04`), and a sample `0A 00` reply to check the TLV table above.
5. Whether live `03 03` pushes need the `02 0B` heartbeat (a request this project would then have to allow).

### 6.2 A1340 (Prime Power Bank 27650): ZX opcodes `05 xx`

The frame and TLV format are the same as above; the opcode family differs: requests `05 id`, acks `0D id`, pushes `05 id`. Everything in this subsection is **Unverified**.

| Opcode | Function |
|---|---|
| `05 01` / `05 15` | battery and device info (old / new firmware) |
| `05 03` | RTC time |
| `05 04` | LCD theme |
| `05 05` | buzzer |
| `05 06` | screen-off time (bit-packed) |
| `05 07` | indicator LED |
| `05 08` / `05 09` | charge / discharge optimization (5 bytes) |
| `05 10` | BLE auto-broadcast |
| `05 20` | reset (magic `59 3C`) |
| `05 21` / `05 24` | port info get / set |

Pushes:

| Opcode | Content |
|---|---|
| `05 0E` | port data |
| `05 0F` | charge state |
| `05 22` | battery temperature |
| `05 23` | screen state |
| `05 25` | port settings |

All-info TLVs include A2 = charge state, A4–A7 = 4 ports, B3 = battery temperature, and B4 = lifetime input/output energy (u24 LE). Field scaling for this model is unknown.

### 6.3 A2687/A120J, A25X7, A1903, A110x, A1341, A269x: Anker's setting names

Anker names the settings of these models with action ids and parameter keys, and reads status back as JSON (`prop_read_device_info`) plus events. Hyper-Beast's findings pair some of these with opcodes (e.g. `0x0207` `action_set_dc_port_switch`). The ids and keys below are **Unverified** except where §13 and §16 map them to verified A2687 opcodes.

| Area | Action ids (param keys) |
|---|---|
| Screen | `action_set_lcd_backlight_brightness` (lcdBacklightBrightness), `action_set_screen_off_time` (screenOffTime[, screenStatus]), `action_set_screen_orientation` (pinDirection), `action_set_gyroscope_switch`, `action_set_language_type` (languageType) |
| Charging mode | `action_set_charging_protocol` (chargingProtocol 0 = AI, 1 = standard, 2 = custom; customChargingProtocolPower, customChargingProtocol), `action_set_charge_mode` (chargingMode 0 fast, 1 AI, 2 compat, 3 custom, 4 safe; customPortPriority …), `action_set_charging_fixed_protocol` (fixedAllocation), `action_set_laboratory_charging_protocol` (protocol bitmask SCP = 1, UFCS = 2, PPS 5–11 V = 4, PPS 5–16 V = 8, PPS 4.5–21 V = 0x10), `action_set_protocol_switch` |
| Ports | `action_set_dc_port_switch` (portNumber, cSwitchStatus), `action_set_dc_port_countdown`, `action_set_port_timer_task`, `action_port_power_heartbeat` |
| Screensaver | `action_set_screen_saver_params`, `action_start_transfer_screen_saver_image` / `action_screen_saver_image_data` |
| Misc | `action_device_reset`, `action_set_tomato_time`, `action_set_night_light_mode`, `action_bind_ble_device_list` (A1903 dock), `action_bluetooth_bind_success` (§14) |
| Readback / events | `prop_read_device_info` → JSON keys such as `c1PowerData{cPowerStatus, cVoltageData (mV), cElectricData, cPowerData (0.01 W)}`, `chargingProtocol`, `screenOffTime`; events `event_current_report`, `event_charge_status_report`, `event_error_code_report` |

These field names match the A2345 TLV fields one-to-one (brightness, screen-off index, per-port protocol mask, VID/PID identification). The A2687 does speak ZX frames (**Verified**, §12); for the other models this needs a BLE capture.

---

## 7. Firmware update

### 7.1 Which path each model uses

Everything in this section is **Unverified** unless marked.

| Model | Online (device on Wi-Fi) | BLE transfer from the phone |
|---|---|---|
| A2345 | MQTT `otaCommand`; the device downloads the image itself | module image, then MCU image (§7.4). There is also a separate "rescue" OTA whose wire format is unknown |
| A2687, A25X7 | MQTT `otaCommand` | as A2345 (§7.4) |
| A91B2 | MQTT `otaCommand` | none known |
| A1340 | n/a | single image (§7.5) |
| A1903, A110x, and the other models of §6.3 | Wi-Fi OTA | wire format unknown |

The A2345 uses the BLE path unless it is on Wi-Fi, with a 20 ms MCU packet interval; the A2687 uses 120 ms. The MQTT path is used only when the device is on Wi-Fi, and cannot be used without Anker's cloud: `otaCommand` is MQTT cmd 6, with payload `{device_sn, account_id}`.

The A2687 and A25X7 update over ZX frames (§5), the same as the A2345.

### 7.2 Finding new firmware (cloud)

Request:

```
POST https://ankerpower-api.anker.com/app/ota/{device_sn}/ALL/update/{current_version}
     (EU: ankerpower-api-eu.anker.com; current_version defaults to "1.0.0.0")
body: {"device_mac": "...", "sub_package": ..., "sub_ota_way": 0, "force_version": 0|1, "device_type": "..."}
```

- **Endpoints:** the single check above, and a batch check `POST /app/ota/batch/check_update`. The general template is `/app/ota/{deviceSn}/{moduleType}/update/{version}`. Both endpoints answer guest requests (§15). **(Verified)**
- **Headers:**
  - `X-Auth-Token` (login token, or the guest token of §15)
  - `gtoken` = md5 hex of the user id (signed in only)
  - `App-Name: anker_power`, `Model-Type: PHONE`, `Os-Type: android`
  - `Country`, `Language`, `Timezone`, `App-Version`, `Phone-Model`, `Os-Version`
  - `X-Terminal-ID` / `X-Auth-TS` (guest only, §15)
  - Without any auth header the server answers 401 `token error`. **(Verified)**
- **Authentication:** a login token or the guest scheme of §15. The server accepted plain JSON bodies from a guest (§15); whether signed-in calls need an encrypted body is open.
- **Response:**
  - `needUpdate`, `current_version`, `change_log`
  - `lastPackage{url, md5, size, version, is_forced, product_code, upgrade_scheme}`
  - `children[]`, one per chip: `device_type` ("mcu", "esp32", "module", …), `sub_current_version`, `force_upgrade`, `full_package{file_path, file_size, file_md5}`
  - Top-level fields **Verified** (guest answers, §15); the contents of a non-empty answer are Unverified.

### 7.3 Download and integrity

- The download is a plain GET of `file_path` with no special headers.
- The file's MD5 should match `file_md5`.
- The image is not unzipped or decrypted on the phone; it is streamed to the device as downloaded.
- **Signing:** the phone sends the device only the size, a CRC-32 (module image) or the first 20 header bytes (A1340). Any signature check happens inside the device or is embedded in the image.

### 7.4 BLE transfer for A2345 / A2687 / A25X7

Framing: commands are ZX frames with function byte 15 (A2345), encrypted. Integers are LE. TLV tags auto-increment from A1.

Sequence:

1. **Check conditions:** send `00 89`. The reply `08 89` gives A2 = status, A3 = condition code, A4 = reboot time, A5/A6 = Wi-Fi/BLE upgrade times.
2. **Module (Wi-Fi SoC) image first**, if `children` has one:
   - Send `00 2E` with:

     | TLV | Value |
     |---|---|
     | A1 | timestamp (u32?) |
     | A2 | userId |
     | A3 | UTF-8 module type |
     | A4 | `01` |
     | A5 | `01` |
     | A6 | u32 size |
     | A7 | u32 CRC-32 (standard reflected 0x04C11DB7, CRC-32/XZ) |
     | A8 | window / interval byte (?) |

   - Reply `08 2E`: A1 = chunk size.
   - Data: `00 2F` = TLV A1 (u16 index) followed by the **raw chunk with no TLV header**. Packets go 2 ms apart, a window at a time.
   - Reply `08 2F`: A0 = status (16 complete, 17 error?), otherwise A1 = next index (cumulative ack, so transfer can resume).
3. **MCU image:**
   - Send `00 63` with A2 = u32 size, A3 = `0A`, A4 = u16 chunk size (default 120), A5 = u16 packet count.
   - On `08 63`, send windows of `00 64` with A2 = u16 index and A3 = chunk, spaced by the per-model interval (20 ms A2345, 120 ms A2687).
   - `08 64`: A2 = next index.
   - The device pushes `04 06` with the final result (A3 progress %, A4 result).
   - Then wait the reboot time and reconnect.
   - Which of `0x63`/`0x64` is start and which data is the likeliest reading, not certain.

Clarifications (from working through the sequence above; none checked on a device):

- **Final push opcode.** This section says the result arrives as `04 06`; §6.1 lists `03 06` as the A2345's "OTA progress" push. Which one the A2687 sends is unknown; accept both. (Unverified)
- **CRC-32/XZ** has the same parameters as the common zlib/PNG CRC-32 (reflected polynomial 0x04C11DB7, init and final XOR 0xFFFFFFFF; check value `CBF43926` for "123456789"). It is sent only for the module image. (Public: the CRC catalog; that the device uses it is Unverified)
- **Frame size.** OTA data is sent encrypted with the session GCM key, so each frame is 10 header/checksum bytes + plaintext + 16 tag bytes. An MCU data request with the default 120-byte chunk, in the §16 envelope, is 137 bytes of plaintext, so 163 bytes on the wire: one write at the A2687's ATT MTU of 295 (at most 292 bytes per write), with no §5.4 fragmentation. The largest chunk that still fits one write is 249 bytes (MCU) or 262 bytes (module). (Arithmetic; the envelope is a guess, below)
- **Not given here, so guessed by `prime-ctl ota` (§7.7):** the body of `00 89`; whether the MCU bodies use typed TLVs behind `A1 01 21` and the `FE 04` trailer (the doc's tags start at `A2`, which fits that envelope); whether packet indexes start at 0; the window size between acks; which `08 89` `A2` value means "ready" and which `04 06` `A4` value means success.

### 7.5 BLE transfer for A1340

The commands use function byte 17, encrypted.

1. Send `00 89`. The reply's A2 = state (1 ok, 2 low battery with A3 = min %, 3 discharging, 4 charging).
2. Send `00 8A` with A2 = u32 size, A3 = u16 0, A4 = the first 20 bytes of the image. It is resent every 10 s, up to 3 times.
3. Reply `08 8A`: A2 = chip count, A3 = reboot time, A4 = chunk size (default 120), A5 = start index (resume), A6 = window (default 5).
4. Send windows of `00 8C` with A2 = **u32** index and A3 = chunk, back to back.
5. The device pushes:
   - `00 8B`: A2 = next index
   - `00 8D`: A2 = 1 means the check passed
   - `00 8E`: install %
   - `00 8F`: A2 = 1 means success
6. Wait the reboot time and reconnect.

### 7.6 OTA open items

- Status codes in `08 2F` / `08 64` other than 16/17/18 (18's meaning is unknown too).
- The A91B2 BLE path.
- The wire format of the other models' OTA and of the A2345 rescue OTA.
- Whether signed-in cloud API calls need an encrypted body.
- Whether flashing a modified image is rejected by the device.
- For the A2687, all of these need a device (or a capture of the official app updating one):
  - the request body of `00 89`, and whether it is a pure query or already puts the charger into update mode;
  - the `08 89` values: which `A2` means ready, what `A3` holds, and the unit of `A4`–`A6`;
  - whether the MCU requests use typed TLVs and a timestamp trailer, and whether the device accepts the default 120-byte chunk;
  - what `08 63` carries (perhaps a resume index, as the A1340's `08 8A` does);
  - how many `00 64` packets the charger takes between `08 64` acks, and what `A3 = 0A` of `00 63` means (perhaps that window);
  - whether `08 64`'s next index counts from 0 and ends at the packet count;
  - the result push's opcode (`04 06` or `03 06`) and success value;
  - whether the charger reboots between the module and the MCU image;
  - whether an abort or end command exists, and what the charger does when a transfer stops half-way (time out and keep the old firmware, or wait for a resume);
  - whether to flash the per-chip `children` images or the whole `lastPackage` when the cloud offers both.

### 7.7 What `prime-ctl ota` does (A2687 only, untested on hardware)

Implemented in `prime_proto::ota` (sans-I/O builders, parsers, and transfer state machine, unit-tested against a simulated charger) and `prime-ctl ota`. Every choice below that §7.4 does not make is a guess; the code marks them the same way.

| Step | What is sent or expected | Conf. |
|---|---|---|
| Image | From an `anker-fw download` directory; size and MD5 checked again against the cloud's metadata. Per-chip images (`children`) are used; `lastPackage` only when no per-chip image is listed, then sent as the MCU image | integrity checks: as §7.3; image choice: guess |
| Locks | Manifest serial = connected charger's serial; the image names the A2687; image version newer than status `A2` (MCU) or basic-info `A3` (module); dry run by default; `--flash` plus the serial typed at a terminal prompt; a separate allowlist only this subcommand uses | — |
| Condition check | `00 89`, function 0x0F, body `A1 01 21, FE 04 <ts>`. Only `A2` = 1 counts as ready (the A1340's value, §7.5); anything else stops before any image byte. **Not sent in a dry run**, since it is not known to be read-only | body and verdict: guess |
| Module image (only with `--include-module`) | `00 2E` as in the §7.4 table with `A8` = 5 (the window); data `00 2F` = `A1 02 <u16 index>` + raw chunk, 2 ms apart, 5 per window; the chunk size from `08 2E` `A1` must fit one write | layout: Unverified; `A8`: guess |
| MCU start | `00 63`: `A1 01 21`, `A2` u32 size, `A3` u8 `0A`, `A4` u16 120, `A5` u16 packet count (all typed), `FE 04 <ts>` | tags: Unverified; envelope: guess |
| MCU data | `00 64`: `A1 01 21`, `A2` u16 index (from 0), `A3` bytes chunk, `FE 04 <ts>`; one every 120 ms; at most 10 unacknowledged | layout: Unverified; index base, window: guess |
| Acks | `08 64` `A2` (`08 2F` `A1`) is the cumulative next index. An older ack is ignored; a repeated one, or 3 s without one once the window is full, means "send again from there", at most 3 times per position. A leading status byte other than 0 (e.g. 0x71 CRC error, 0x72 firmware error), or `A0` = 17 or any other code than 16, stops the transfer | Unverified |
| Start replies | Up to 10 s each; resent up to 3 times (as the A1340 does, §7.5) | guess |
| Result | `04 06` or `03 06` push (`A3` %, `A4` result), up to 60 s after the last ack. Then it waits the reboot time (`08 89` `A4`, read as seconds, 10–300 s; else 60 s), reconnects read-only and compares the firmware version: only a changed version counts as success | Unverified |
| Ctrl-C | Stops at once and sends nothing more: no abort or end command is documented | — |

**The app** (experimental, untested on a charger) runs the same checks and transfer through the shared `prime-update` crate, with stricter locks: MCU image only (no module image, no `--allow-old`), the model must be Supported, and the serial typed in a confirmation dialog must match the one the charger reports on the transfer's own session. That session's allowlist holds only status, `00 89`, `00 63`, and `00 64` and exists only for the confirmed transfer; the app's normal lists refuse every update request. Cancel stops sending at once, as Ctrl-C does. Afterward the app reconnects read-only and reports success only if the firmware version changed.

---

## 8. Cloud usage summary

- The Anker app logs in to Anker's cloud for its own features: device list, binding, product config, OTA checks.
- For local BLE control, the only account-derived input is the account ID string. See §4.4.
- The cloud product config can choose the encryption scheme per model, but is optional (§4.2).
- **Firmware discovery:** with a login, use the user's token (`X-Auth-Token`, §7.2). Without one, use the guest terminal ID and token from §15. The server accepts the guest form, but for the A2687 it has only returned empty answers so far (§15). The download URL itself appears to be a plain CDN URL (Unverified).

---

## 9. Recommended Rust crates and approach

| Concern | Recommendation |
|---|---|
| BLE | **`bluer`** (official BlueZ D-Bus bindings, tokio): scan with a discovery filter on UUID `0000ff09-…`/`00002215-…`, connect, GATT write-without-response or write-with-response (test both), `notify()` stream on `…0003`. Request MTU via BlueZ (`AcquireWrite` gives the negotiated MTU). In Flatpak use `--system-talk-name=org.bluez`. |
| Crypto | `aes` + `cbc` (with `block-padding` PKCS7), `aes-gcm` (custom AAD and 12-byte nonce), `p256` (`ecdh` feature) for P-256 ECDH, `rand_core`/`getrandom`. |
| Framing | A small hand-written codec (`bytes`/`nom` optional): frame builder/parser, XOR checksum, TLV map (`BTreeMap<u8, Vec<u8>>`), fragment reassembly. Unit-test it against published hex dumps (djui/ankered's tests, LYJW131's captures) and our own captures. |
| Model | A `Device` trait with per-family opcode tables (A2345/A91B2 `02/0A/03`, A1340 `05/0D/05`), a session state machine for the three key schemes, and a background heartbeat task (`02 0B`) for live data. |
| Firmware | `reqwest` (rustls) for the cloud check and download, `md-5`/`sha2`/`crc32fast` for verification, chunked upload with backpressure on acks. |
| UI | `gtk4-rs` + `libadwaita-rs` (relm4 optional). Show the capability bitmask (B7) to enable or disable settings per firmware. |
| Testing | Capture real traffic: Android HCI snoop log + Wireshark, or a `btmon` capture against the Linux implementation. |

Suggested order:

1. A2345 / A91B2 / A1340 (specified here; verify on hardware).
2. Capture the A2687 / A1903 / A110x traffic to see whether it uses the same ZX frames (done for the A2687, §12).
3. Firmware update last; it is the riskiest step.

---

## 10. Open questions / needs a real device

1. **Account binding.** A bound A2687 refuses a different `userId` (§12). Is a factory reset (button) enough to clear the binding? Is the AES-V1 initial key really `userId[0:16]`, and what happens when the userId is shorter than 16 chars?
2. **Which key scheme** each Prime model uses in practice (bit 6 of TLV A3/A6), and the exact cleartext/ciphertext boundaries of the handshake steps. Answered for the A2687 (§12): Secure ECDH, encrypted from the first frame.
3. **GCM details**: nonce = per-session 12 bytes, AAD = the 16-byte constant, tag appended. Answered for the A2687 (§11, §12).
4. **Fragment layout** (§5.4) and the exact MTU / chunk size; also whether writes must be with-response (the A2687 accepts write-without-response).
5. **Advertising payload**: the manufacturer-data layout (PN code, serial, MAC, flags). Capture adverts from each model.
6. **Other models of §6.3** (A120J, A25X7, A1903, A110A/B/G, A1341, A2692/3/7): the wire format. Sniff one session per model; check for the `FF 09` magic. The A2687 uses ZX frames (§12).
7. Value enums: screen timeout indices, brightness range, theme ids, hour format, the 7-byte custom charge mode, timed-task bytes, port-record bytes 7–9; A1340 units.
8. Firmware update: see the open items at the end of §7.
9. Whether the `FE` timestamp TLV is checked by the device (a timestamp-verification status exists), and the tolerance.

---

## 11. What the public A2687 implementations add

These findings come from the projects in §1. Most have since been confirmed on our own charger (§12).

**What they confirm:**

- The A2687 speaks the ZX frames of §5.1 (`FF 09`, LE length, XOR checksum, flag `0x40` = encrypted, `0x08` = response) over the 8c85 GATT set. This settles §6.3/§10.6 for the A2687, at least for the handshake and status. Writes are without response.
- Secure-scheme constants (§4.3): key `B8FF…0559`, nonce `6BA3…5D1F`, and AAD `3322…DDCC` are exact. **The nonce is the 12-byte buffer and the AAD the 16-byte constant** (§10.3). The tag is appended. After ECDH (P-256, 64-byte X‖Y in A1 of `00 21`), the session key is secret[0..16) and the nonce secret[16..28), with no KDF.
- The legacy ECDH scheme: AES-128-CBC with key secret[0..16) and IV secret[16..32) (jonnytest1). djui/ankered falls back to it when the GCM handshake gets no answer. A published capture of an older A2687 firmware shows the §4.1 handshake in **plaintext**, with `A2` = a 36-character user ID, and then CBC.
- Status codes work as described in §4.4: write acknowledgements start with a status byte (`00 A1 01 31 …` = success, `04 …` = parameter error).

**What they correct or add:**

- **The handshake is encrypted from the first frame on current A2687 firmware.** `00 01`, `00 03`, `00 29`, `00 05`, and `00 21` are all sent with the fixed GCM key (byte 7 `|= 0x40`). Only after `00 21` does the session key take over. Order: `00 01 → 00 03 → 00 29 → 00 05 → 00 21 → 00 22 → 00 27`. Older firmware sends connect, negotiation, and pubkey in cleartext.
- **Request bodies differ from §4.1.** `00 01`, `00 03`, and `00 29` carry no `A2` user ID. `00 05` is `A1 ts, A3 20, A4 29 01, A5 44, A6 02`. `00 22` is not "get AES key" but `A1 ts, A3 80 8F FF FF` (i32 −28800, the POSIX offset of UTC+8), `A5 "CST-8"`, and gets no reply. `00 27` is `A1 ts, A2 <account ID>`, also with no reply.
- **`00 27` needs the real Anker account ID.** This is a 40-character lowercase hex string, the `uid` header of the app's HTTPS calls. Without `00 27`, the charger answers `02 00` but never starts the 1 Hz `03 00` push stream or answers `02 0A`. The sources disagree on whether any 40-character ID works ("the ID only marks the session", LYJW131 README) or only the owner's (A/B test in `docs/charger.md`). The ID is not stored on the device. Our test (§12) found that only the owner's ID works.
- **Bind `00 23` is not used** by any of these A2687 implementations.
- **Function type (byte 6) is `0x0F` for post-handshake commands** (`02 00`, `02 0A`, settings, screensaver) and `0x01` for the handshake. Device frames vary bytes 4–6 (`03 01 0F`, `03 01 11`).
- **The status poll `02 00` body is `A1 01 21, FE 04 <u32>`**, a bare (untyped) timestamp trailer, rather than `F0: 01 00 00 00` + `FE 05 03`. The realtime poll is `02 0A`: `A1 01 21, A2 = bytes "US", A3 = bytes <account ID>, A5 = u8 1, FE 04 <u32>`. AnkerLinker polls both about every 6 s.
- **The firmware reuses the same GCM nonce for every post-handshake frame**, in both directions. LYJW131 used this to decrypt captures by XOR.
- **A2687 status TLVs** (`03 00` / `02 00`): `A5`/`A6`/`A7` = C1/C2/C3 port records as typed bytes `04, mode, mV u16, mA u16, cW u16`. `AC`–`AE` = cable descriptors. `B4` = attached-device VID/PID. `A9` = brightness 0–100. `E1` = the screensaver picture on screen (§17.5). The A2687 has no numeric temperature.
- Some firmware prefixes multi-part reports with one extra byte before the ciphertext (AnkerLinker retries GCM on `body[1:]`). This is presumably the §5.4 fragment marker; jonnytest1 reads it as high nibble = index, low nibble = total.
- Advertised name prefix `ASHDJW…` (A2687).

## 12. Live test: A2687, firmware v1.6.1.0 (December 20, 2026)

`prime-probe probe <MAC> --try-status` (defaults: `--scheme auto`, GCM layout nonce-aad, write-without-response), run from rootless Podman on a Fedora Silverblue host via BlueZ. One A2687, bound to the account whose ID was supplied, no loads plugged in. Everything below is **confirmed on hardware**.

- **GATT:** service `8c850001-…`, write `…0002` (write and write-without-response), notify `…0003` (read and notify). ATT MTU 295; the device reports MTU 297 in negotiation TLV `A2` (`29 01`).
- **Advertised name:** the serial number (`AQLDJW…`), not a model string.
- **Handshake:** works exactly as §11 describes, with every request from the first frame on encrypted under the fixed GCM key/nonce/AAD of §4.3, in order 0001 → 0003 → 0029 → 0005 → 0021 → 0022 → 0027. All replies came back with status 0x00.
  - Negotiation flags: `A3 = 0x44` (bit 6 set), `A4 = 01`, `A5 = 02`, no `A6`.
  - After `00 21`: key = shared_x[0..16), nonce = shared_x[16..28), same fixed AAD. Our nonce-aad guess is correct.
  - `00 22` carries the time-zone string (`A5 = "CST-8"`), not a key exchange.
  - `00 27` with `A2` = the owner's 40-hex Anker account ID succeeds. Bind (`00 23`) was not needed and was not sent.
- **Replies** set bit 0x08 in the group byte (`48 xx`, `4A xx`), plus 0x40 when encrypted. Reply payloads start with a status byte, then TLVs.
- **Frame bytes 4–6** are `03 00 01` on requests and handshake replies, but `03 01 11` on status replies and pushes. So byte 5 isn't a constant 0, and the function byte differs between direction and stream (0x0F out, 0x11 back).
- **Basic info (`00 29`):** `A2 = "Charging"`, `A3 = "v0.0.5.2"`, `A4` = serial, `A5` = MAC (6 bytes) followed by the serial's tail.
- **Firmware version:** status `A2 = u16 0x064A = 1610`, which matches the cloud's `v1.6.1.0`. So the cloud and app version lives in status `A2`. Basic info's `v0.0.5.2` is a different component; presumably the BLE module.
- **Status (`02 00`, function 0x0F, body `A1 01 21` + `FE` timestamp):** 25 TLVs, the same set as the 1 Hz `03 00` pushes (11 pushes in 10 s).
  - `A5`–`A7`: port records, all zero with nothing plugged in.
  - `A9 = 80`: brightness.
  - `AC`–`AE`: identical descriptors `01 00 2c01 0000 2c01 0000 0300`.
  - `B4`: `FAFF FBFF` ×3, i.e. no attached device.
  - `FE`: device time 0, so the clock isn't set.
- **Realtime poll (`02 0A`)** with body `A2 = "US"`, `A3` = account ID, `A5 = 01`: replies with `A1 = 0x31, A2 = 0`.

**Under load** (second run, one device charging from C1, about 78 W):
- **C1 record:** `A5 = 04 | 01 | 90 4E | 4D 0F | B7 1E`. That's type 4, then active = 1, then u16 LE millivolts (0x4E90 = 20112 mV), u16 LE milliamps (0x0F4D = 3917 mA), and u16 LE centiwatts (0x1EB7 = 7863 = 78.63 W).
  - 20.112 V × 3.917 A = 78.78 W, which agrees with the reported power to within 0.2%.
  - **Confirmed layout:** `type(04), active u8, mV u16, mA u16, cW u16`, all little-endian.
- **C1 descriptor `AC`:** the second-to-last byte changes from `03` (idle) to `02` (charging). Probably a per-port state (but see §16.2: it is the cable class).
- **`B4`:** C1's VID/PID pair changes from `FAFF FBFF` (no device) to `0000 0000`, i.e. a device is attached but unidentified.
- 12 pushes in 10 s, with values moving each second (78.06–78.83 W).

**Non-owner ID** (third run, random 40-hex ID): every step through `00 22` succeeds. Then `00 27` is **refused** with status `0x09` (authentication needed), payload `A1 = 1E 00` (u16 30; meaning unknown, perhaps a lockout in seconds or a retry budget). No status is sent and the session goes no further. **The charger enforces its bound owner:** a client needs the Anker account ID the charger is bound to. A charger bound only to a guest terminal ID would need that ID, or a re-bind; untested.

Still open: what `A1 = 30` in the refusal means, how to bind an unbound or reset charger (`00 23`), the meanings of `AB`/`AF`–`B3`/`E0`/`E2`, and all setting writes (since done: §13, §16).

## 13. A2687 screen brightness write (`02 04`)

**Confirmed on hardware (December 20, 2026, A2687 v1.6.1.0, `prime-ctl brightness … 40`):** the charger acked with `4A 04`, status 0x00, and status `A9` read back 80 → 40. The screen changed.

Implemented in `prime_proto::requests::set_brightness` and `crates/prime-ctl`. **Not yet run on the user's charger.**

| Item | Value | Source | Conf. |
|---|---|---|---|
| Opcode | `02 04` (`42 04` with the encrypted flag) | A2345 `02 04` (§6.1, ack `0A 04`); Hyper-Beast's findings (official enum: "screen brightness `0x0204`, `lcdBacklightBrightness` percent"); AnkerLinker `CmdScreenBright = 0x0204`; djui/ankered tests assert command `0x4204` | **Verified**; Public |
| Function byte | `0x0F` (as every post-handshake A2687 command) | AnkerLinker `sendCommand(0x0f, ...)`, djui `group: 0x0F`, Hyper-Beast `sendEncryptedCommand(0x0F, ...)` | **Verified**; Public |
| Body | `A1 01 21`, `A2 02 01 <percent>` (typed u8), `FE 04 <u32 LE unix time>` (bare trailer) | the "single-value envelope": djui `singleValueFields` and its test (`A2 = 01 4B` for 75%), AnkerLinker `SingleValueTLV`, LYJW131 `docs/charger.md` ("`0x0204` with the official single-value envelope ... does change `0xA9`") and `NOTES.md` ("`FE 04 <epoch>` ... Brightness uses that") | **Verified**; Public |
| Example (75%, t = 1) | `a1 01 21 a2 02 01 4b fe 04 01 00 00 00` | our unit test, matching djui's published plaintext | Public |
| Reply | `0A 04` (`4A 04`), payload starts with a status byte (`00` = success) | Hyper-Beast response enum, djui "Screen brightness acknowledged" | **Verified** |
| Readback | status TLV `A9` (typed u8, `01 50` = 80) in `02 00` and in the `03 00` pushes | §12 (live value 80); LYJW131 saw `A9` change after the write | **Verified** |
| Range | 0–100 per the status field. Public UIs use a lower minimum: djui clamps to 25–100, AnkerLinker's slider is 10–100 (step 5), the WebBLE page 5–100 (step 5). Whether 0 turns the screen off or is clamped by the firmware is untested. | — | Unverified for < 25 |
| Account | applies with `00 27` `A2` = the bound account ID alone; `A3` (the official "password") is not needed | LYJW131 `NOTES.md` | **Verified**; Public |

LYJW131 tested on a unit reporting module version `v0.0.5.1`; djui and AnkerLinker do not state firmware versions. The user's charger is v1.6.1.0 (module `v0.0.5.2`). Licenses: see §1.

## 14. Binding a charger to an ID ("guest mode")

The charger answers only the ID it is bound to (§12). The official app without login uses a server-issued terminal ID (§15). Guest mode does the same in spirit: we generate a 40-hex ID once and bind a freshly reset charger to it. **Binding is untested on hardware.**

What is known:

- **The official A2687 handshake has no `00 23`.** Hyper-Beast's findings list the GCM handshake commands as `0001`, `0003`, `0029`, `0005`, `0021`, `0022`, and `0027` (`A1` timestamp, `A2` user ID, `A3` password). No bind command appears, and no public A2687 implementation sends `00 23` (§11). (Public)
- **The A2687 bind action is `02 0A`.** Anker's official enum names `0x020A` "Bluetooth bind success" (Hyper-Beast's findings). Its action `action_bluetooth_bind_success` takes a country code (default "US"), a request source, and the charging user ID (the user ID, or the terminal ID as fallback) (Unverified). The bytes public tools send as the "realtime poll" (`A2` = bytes "US", `A3` = bytes ID, `A5` = u8 1, bare `FE`) are exactly that action. The A2345 builds `02 0A` bind success with `A2` = region and `A3` = userId (§6.1). (Public for the opcode; Unverified that it is what binds)
- The official app sends `02 0A` with the current ID on every connect (Unverified). Our probe sent it with the owner's ID and got `A1 = 31, A2 = 00` (§12; **Verified**).
- `00 23` (§4.1: `A1` timestamp, `A2` userId, `A3` UTF-8, probably region or user name) is listed for the A2345 family; its `A3` meaning is Unverified.
- After a reset (hold the button about 7 s, per Anker's FAQ) the charger should accept a new owner. Whether `00 27` with a new ID then succeeds, or returns a status meaning "not bound", is unknown. LYJW131's claim that "any 40-character ID works" and its A/B test (a different ID made the screensaver stop showing) fit an unbound or re-bound unit.

What we implemented (`prime-ctl bind`, `--yes-rebind` required; the app's "Pair this charger"):

1. The normal handshake with the guest ID, tolerating a refusal at `00 27`.
2. `02 0A` bind success: `A1 01 21, A2 03 04 'U' 'S', A3 29 04 <40-char ID>, A5 02 01 01, FE 04 <u32>` (`prime_proto::requests::bind_success`), function `0x0F`. prime-ctl can send `00 23` instead or as well (`--method legacy-0023|both`, handshake TLVs `A1 ts, A2 ID, A3 "US"`, function `0x01`).
3. Disconnect, reconnect with the same ID, read `02 00`: success means the bind held.

Confidence that step 2 binds a reset A2687: **medium** (Unverified). If it fails, the next things to try are `00 23` and a capture of the official app pairing a reset charger.

## 15. Firmware checks without an account (cloud guest mode)

Question: can update checks be done without signing in, the way the app works without an account? Short answer: **Anker's servers accept guest authentication, but for an A2687 the guest answers were always empty.** Tested December 20, 2026.

**Guest authentication:**

1. Before its first request, a client with no login requests a terminal ID: `POST {base}/passport/terminal_id`, body `{"gen_key": ""}`, sent unencrypted. The reply is `{"data": {"terminal_id": "<uuid>"}}`. The terminal ID is this **server-issued UUID** (36 characters), not a locally generated value. (**Verified**)
2. Every HTTP call carries the normal header set of §7.2, except the auth part:
   - signed in: `X-Auth-Token` = login token, `gtoken` = md5(user_id);
   - guest: `X-Auth-Token` = **`sha1_hex("<unix seconds>" + visitorSecret)`**, plus `X-Terminal-ID` = the stored terminal ID and `X-Auth-TS` = the same seconds. The production visitor secret is `Au_9BYv9ww2VWqD9rCW@` (**Verified**); the test environment's is `MM*_7_yxdHm8kQco8AyC` (Unverified).
3. Guest clients also log in to Anker's IoT (MQTT) service as a visitor with the terminal ID and the visitor secret. That protocol is not documented here. (Unverified)
4. The firmware check is the same call as for a signed-in user (`/app/ota/{sn}/ALL/update/{version}`, with `device_type` and `sub_package`), sent with the guest headers. No separate guest OTA endpoint is known. (Unverified that the app does this; the call itself is **Verified** below)

**Live probes**, no credentials, A2687 `AQLDJW61G20701274`. Nine requests in total. (**Verified**)

| Request | Result |
|---|---|
| `POST /passport/terminal_id` (eu), guest headers with empty `X-Terminal-ID` | 200, `{"code":0,"data":{"terminal_id":"<uuid>"}}` |
| `POST /app/ota/{sn}/ALL/update/v1.6.1.0` (eu), guest headers | 200, code 0, `needUpdate:false`, `current_version:""`, all-empty `lastPackage`, `children:null` |
| `POST /app/ota/batch/check_update` (eu), guest headers | 200, code 0, `update_infos:[]`, `popup_info.need_update:false` |
| same single check with version `1.0.0.0`; with `v1.0.0.0` + `device_type:"A2687"`; on the com host (`1.0.0.0`) | each 200 with the same empty answer |
| single check without any auth header | 401, `{"code":401,"msg":"token error"}` |

Fixtures: `crates/anker-cloud/tests/fixtures/{terminal_id,ota_guest_single,ota_guest_batch,ota_guest_no_token}.json`.

**Interpretation:**

- The guest scheme is right: the server rejects a request without it (401) and accepts it (code 0). (**Verified**)
- The empty answer even for `1.0.0.0`, with an empty `current_version`, suggests the server has no device record to match for this caller. Possible reasons: the device must be bound to an account, or registered to the terminal ID (perhaps by the IoT visitor login or a BLE bind report); guests may be filtered; or there is simply no newer firmware. Which one it is was not determined. (Unverified)
- To settle it, run a signed-in `anker-fw check <SN>` for the same charger. If it lists a package, guest checks don't work for real; if it is empty too, guests are just as good. (open)

**Implemented:** `anker_cloud::Auth::Guest`, `AnkerClient::request_terminal_id` / `with_guest`, and `anker-fw check|download <SN> --guest [--region] [--country]`. The terminal ID is cached in `guest.json`. The CLI flags an empty guest answer as inconclusive. Overall confidence that guest checks give real update information: **low to medium** until the comparison above is done.

Side note for §14: the terminal ID, which the official app uses as the BLE charging user ID when nobody is signed in (Unverified), is a 36-character UUID, not 40 hex characters (**Verified**). The BLE consequence is untested.

## 16. A2687 settings writes (ports, charging mode, screen)

**Confirmed on hardware (December 20, 2026, A2687 v1.6.1.0, `prime-ctl selftest --no-power-cap`, laptop charging from C1 at about 38 W):** every write below was acked with status 0x00 and read back as expected, then restored.
- screen-off `02 03` (A8 0 → 1 → 0);
- orientation `02 0B` (AF 2 → 0 → 2; it also cleared auto-rotate B2, as predicted);
- auto-rotate `02 0D` (B2 1 → 0 → 1);
- port off/on `02 07` for C2 and C3 (AD[1] and AE[1] 1 → 0 → 1). C1 was skipped because it was in use;
- charging mode `02 06` (AA 0 → 1 → 0).

When the charging mode went to standard, C1's descriptor AC also changed its second-to-last byte from 02 to 03, and it stayed 03 after AI was restored. So that byte isn't a fixed cable class. It changes on renegotiation; likely the active charging protocol or power class (Unverified).

**Custom profile (`02 06`, second run):**
- **Mode value 2 is "custom".** The charger acked with status **0x04** rather than 0x00, but it applied the write anyway:
  - AA went 0 → 2;
  - B3 went FF → 01, and stayed 01 after AI was restored;
  - AB went from `00 00 0f 2d 00 02 3b 00` to `01 00 64 1e 1e 3b 3b 3b`, i.e. active flag, auto-exit, C1 = 100 W, C2 = 30 W, C3 = 30 W, then three bytes of 0x3B (59, meaning unknown).
- **After AI was restored,** AB kept the new limits with the active flag cleared (`00 00 64 1e 1e …`). So the stored profile was overwritten; the selftest didn't restore the old `0f 2d 00 02 3b 00`.
- **Mode value 4:** acked 0x00, but AA stayed 0. Not custom.
- **What 0x04 means is unknown.** Perhaps one field, such as the A4 port masks, was rejected while the rest applied.
- **Whether a limit actually holds a port back was untested here:** C1 drew about 26 W under a 100 W limit.

**Custom profile, enforcement run (`prime-ctl power-cap`, December 20, 2026):** C1 15 W, C2 45 W, C3 0 W, held 20 s with a device on C1.
- Before the write, total output read 25.77 W (all of it C1).
- Acked 0x04 again; AA went 0 → 2.
- C1 dropped to 0 W (renegotiation), climbed through 4.8 and 11.8 W, then held at **12.1–12.2 W** for the rest of the hold. That is under the 15 W limit and about half of the earlier draw, so **the per-port limit is enforced** (Verified). 12.2 W may be the nearest PD level the device picked under 15 W; a run with a higher limit would show how closely the charger tracks the number.
- Writing AI (`02 06` 0) acked 0x00 and set AA to 0; output read 0 W right after, as the ports renegotiated again.
- AB now holds 15/45/0 W, the user's own stored profile.

**Selftest with the profile restore (`prime-ctl selftest`, December 20, 2026):** 17 writes, every one applied and restored. C1 was powering a device (21.5 W), so its switch was skipped.
- The stored profile was saved as `AB = 04 00 00 0f 2d 00 3b 3b 00` (15/45/0 W, masks `3b 3b 00`).
- The test profile 100/30/30 W replaced it. Writing it back in mode 2 and then switching to AI left `AB` byte-identical to the original, masks included (**Verified**). This is how travel mode puts the user's profile back.
- Both mode-2 writes acked 0x04 and applied, as before.
- Switching to standard mode changed C1's `AC` second-to-last byte from 02 to 03 again (renegotiation).

`prime-ctl selftest` tries each write below and restores it (A2687, firmware v1.6.1.0, module `v0.0.5.2`). Implemented in `prime_proto::settings` (bodies, reflecting field) and `prime_proto::a2687` (status decoding).

**Envelope.** Every write uses function byte `0x0F` and the brightness envelope of §13: `A1 01 21`, the fields as typed TLVs (`<tag> 02 01 <u8>` for a byte), then `FE 04 <u32 LE time>`. The reply `0A xx` (`4A xx`) starts with a status byte. LYJW131 found that an ack only proves the opcode exists (a garbage body to `02 1F` was acked), so **every write must be confirmed from status**. Port index: 0 = C1, 1 = C2, 2 = C3.

### 16.1 The writes

| Setting | Opcode | Body after `A1 01 21` | Values | Reflected in | Conf. |
|---|---|---|---|---|---|
| Port on/off | `02 07` | `A2 02 01 <port>`, `A3 02 01 <0 off / 1 on>` | — | `AC`/`AD`/`AE` byte 1 (after the `04` type byte) | **Verified** |
| Screen-off time | `02 03` | `A2 02 01 <idx>` | 0 = 30 s, 1 = 1 min, 2 = 5 min, 3 = 30 min, 4 = 12 h | `A8` (typed u8) | **Verified** (0, 1); Public (enum) |
| Screen orientation | `02 0B` | `A2 02 01 <dir>` | 0 = up, 1 = left, 2 = down, 3 = right. Also switches automatic rotation off (`B2` → 0) | `AF` (typed u8) | **Verified** (0, 2); Public (enum) |
| Automatic rotation | `02 0D` | `A2 02 01 <0/1>` | — | `B2` (typed u8) | **Verified** |
| Charging mode | `02 06` | `A2 02 01 <mode>` | 0 = AI ("intelligent", default), 1 = standard, 2 = custom (§16.3) | `AA` (typed u8) | **Verified** |
| Custom profile (power caps) | `02 06` | `A2 02 01 02`, `A3 06 04 <profile, autoExit, C1 W, C2 W, C3 W>`, `A4 0A 04 <C1 mask 00 00, C2 mask 00 00, C3 mask 00 00>` | each port 0 (off) or 15–140 W, total ≤ 160 W | `AA` = 2; `AB` = the stored profile | **Verified** (applies, acked 0x04; a 15 W limit held C1 at 12.2 W) |

Sources:

- **Port on/off.** Same opcode and body in Hyper-Beast's `AnkerPrimeWebBle_A2687.js` and findings (the official enum names `0x0207` `minicharge_SetPortSwitch`, action `action_set_dc_port_switch {portNumber, cSwitchStatus}`), AnkerLinker (`PortPowerTLV`), silviot/anker-bt-charger-webui, and djui/ankered. silviot reports port switches **working on hardware, read back from status**, on module firmware v0.0.3.7 and v0.0.5.2 (the user's module version). The A2345 uses the same `02 07` with `A2` = port, `A3` = on (§6.1).
- **Screen-off time.** Opcode and enum agree in Hyper-Beast, AnkerLinker (`screenOffLabels`), silviot (tested, "reads A8"), djui, and didim99 (VERIFIED). LYJW131's push capture has `A8 = 01 01` (1 min).
- **Orientation and automatic rotation.** Same opcodes and enum in Hyper-Beast, AnkerLinker, silviot (both tested; "reads AF, also clears B2"), djui, and didim99 (VERIFIED). **Caution:** didim99 also sends `02 0B` with a bytes-typed `A2 = 04 010003150101000000` as a "realtime trigger". Never send anything but a typed u8 to `02 0B`.
- **Charging mode.** `0x0206` with `A2` = mode in Hyper-Beast, AnkerLinker, silviot, djui, and didim99, all reading it back from `AA` (LYJW131's capture: `AA = 01 00`, AI). silviot did not test mode writes ("they could interrupt charging"); our selftest has (above).
- Licenses: see §1.

### 16.2 Status TLVs, updated

| TLV | Content | Conf. |
|---|---|---|
| `A8` | screen-off index (16.1) | **Verified**; Public (tested by silviot) |
| `AA` | charging mode | **Verified** |
| `AB` | stored custom profile: `04, active, autoExit, C1 W, C2 W, C3 W, C1 mask, C2 mask, C3 mask`. LYJW131's value `04 00 00 00 37 69 00 3b 3b` reads as C1 0 W (mask 0), C2 55 W, C3 105 W (masks `3B`), total 160 W | **Verified** for active flag and port watts (§16 custom run); Unverified for the rest |
| `AC`–`AE` | port control: `04, switch, countdown running, countdown u32 LE s, remaining u32 LE s, cable class, charging info` | **Verified** for switch; Public for the rest |
| `AF` | orientation | **Verified**; Public |
| `B0` | device language (0 EN, 1 ZH, 2 JA, 3 DE; write `02 02`, not implemented) | Unverified |
| `B2` | automatic rotation | **Verified**; Public |
| `B1`, `B3`, `E0`, `E2` | still unexplained (LYJW131: `B1 = 01 00`, `B3 = 01 ff`, `E0 = 04 48000000`). `B1` may be the fixed allocation of standard mode (a guess). `B3` went FF → 01 on the first custom-mode write | — |

**Correction to §12:** in `AC`–`AE` the second-to-last byte is the **cable class**, not a charging state: 0 = 3 A/60 W, 1 = 5 A/100 W, 2 = EPR/240 W, 3 = no cable (Hyper-Beast, AnkerLinker, djui). Under load it went `03` → `02`: an EPR cable was plugged in. The last byte identifies fast-charge devices (0 none, 1 Apple PD, 2 Samsung Fast, 3 Samsung Super Fast). Our idle value `01 00 2c010000 2c010000 03 00` reads as: on, no countdown, countdown 300 s, remaining 300 s, no cable. (But see the renegotiation note at the top of §16.)

### 16.3 Capping total output (travel mode, roadmap item 2)

**No total-power cap or "travel/low-power" mode is known for the A2687.** The only cap is a **custom charging profile** with a per-port limit. Travel mode would have to build one whose port limits add up to about 65 W (e.g. C1 35 W, C2 15 W, C3 15 W, or 65 W on one port with the others off).

- **Body** (Hyper-Beast, "a high-confidence inference rather than a captured official packet"): see 16.1. `A3` is the 5-value list `[profile, autoExit, C1, C2, C3]`, and `A4` gives 3 bytes per port, `[mask, 0, 0]`. The charger stored these values in `AB` (**Verified**). Limits 15–140 W per port and 160 W total come from Hyper-Beast, didim99, and djui (Public).
- **Mode value:** 2 (**Verified**). Hyper-Beast, AnkerLinker, silviot, and djui give 4; didim99 gives 2 ("custom is 2 in the official app"). On our charger 4 left `AA` at 0.
- **Protocol mask bits** (Hyper-Beast): `01` SCP, `02` UFCS, `04` PD 12 V, `08` PPS 5–11 V, `10` PPS 5–16 V, `20` PPS 4.5–21 V. The default `3B` matches `AB`. didim99 omits `A4` for firmware with its own protocol management.
- **Leaving custom mode:** write `02 06` with 0 or 1. didim99 says there is no separate exit command; `autoExit` returns the charger to AI mode when the load stops.
- **Fixed allocation in standard mode** is `02 05` (`A2` = 0/1). The sources disagree on which value is "dual laptop" and which "C1 priority", and no status field is known. Not a cap; not implemented.
- Confidence: the profile is stored, the mode applies, and a port limit holds the port back (**Verified**, §16 enforcement run). How closely a port tracks a higher limit is untested.

### 16.4 Related, not implemented

- Port countdown `02 09`: `A2 02 01 <port>`, `A3 05 04 <u32 LE seconds>` (bytes-typed, not u32-typed). It switches the port off after the time; 0 is said to cancel. Reflected in `AC`–`AE` bytes 2–10. Tested by silviot. Left out because a failed cancel would switch a port off later, after a test has finished.
- Language `02 02` (`B0`), device identification `02 0F`, port history `02 0C` (a read), protocol management `02 1D` (body from the cloud; a guessed body was refused with `04`), laboratory protocols `02 10`, custom mode switch/delete `02 08` (no payload known).
- None of these are on any allowlist.

### 16.5 What the app and `prime-ctl` do

- **App** (`net.davidstrauss.PowerManager`): rows for the verified settings (port output, charging mode AI/standard, screen-off time, orientation, automatic rotation). Each shows the reported value and writes, then confirms from status, like brightness. Its allowlist adds `02 03`, `02 06`, `02 07`, `02 0B`, and `02 0D`.
- **App travel mode:** the only place the app sends the custom profile. The allowlist takes `02 06` with a profile only for mode 2 and watts inside the limits in 16.3 (each port 0 or 15–140 W, 160 W total). Before its first write the app saves `AB` and the charging mode (`AA`) to disk. It writes `02 06` with mode 2, profile 1, auto exit off, the computed watts, and the default protocol mask `3B` for each port with a limit (0 for a port at 0 W), and counts the write as applied only when status shows `AA` = 2 and `AB`'s watts match; the 0x04 ack is ignored. When travel mode ends it writes the saved profile back (custom mode with `AB`'s own watts, auto exit, and masks, skipped if `AB` already holds them) and then the saved charging mode, the same restore `selftest` does.
- **`prime-ctl`:** `port`, `charging-mode`, `screen-timeout`, `orientation`, `auto-rotate` (one write each, with read-back and a `RESULT` line); `power-cap` (experimental, restores the mode after 10 s); `selftest`.
- **`selftest` safety:** it never switches a port that is delivering power (the busiest one is named), and it restores the charging mode about 3 s after changing it. The power-cap step saves `AB` first; afterward it writes the saved profile back (custom mode with `AB`'s own watts, auto exit, and masks), restores the mode again, and prints a `RESULT:` line saying whether `AB` matches what it was (every byte but the active flag). It judges the custom-profile write by the read-back (`AA` = 2 and `AB`'s watts), not by the 0x04 ack. It stops at the first refusal or unexpected read-back and restores, newest first, whatever it changed. Its table prints every status TLV before and each TLV a write changed, so unexplained fields can be matched to settings.

---

## 17. A2687 custom screensaver picture (`02 1F`, `02 20`, `02 21`)

**Not yet run against our charger.** Three public implementations agree byte for byte:

- [LYJW131/anker-prime-ble](https://github.com/LYJW131/anker-prime-ble) (`docs/screensaver.md`, `NOTES.md`, `internal/ff09/cover.go`, `internal/cover/encode.go`) worked out the layouts from captures of the official app and **tested uploads on an A2687** with module firmware v0.0.5.2, with picture ids 1001 and 1002 and no cloud.
- [djui/ankered](https://github.com/djui/ankered) (MIT; `AnkerProtocol.swift`, `ScreensaverImage.swift`, `ChargerBluetooth.swift`, with hex test vectors that our unit tests reproduce). djui credits [qzz0518/Charker](https://github.com/qzz0518/Charker) as a cross-check.
- [silviot/anker-bt-charger-webui](https://github.com/silviot/anker-bt-charger-webui) (`src/lib/ff09.js`, `src/views/Screen.svelte`). silviot reports that on module v0.0.3.7 the upload finished but no picture appeared and the connection dropped. On v0.0.5.2 it worked.

Hyper-Beast's findings name `0x021F` only as the multi-parameter screensaver command. Everything below is **Public** unless marked otherwise.

### 17.1 The picture

- A **240×240 baseline JPEG** at quality 85 (all three). Every picture the official app uploaded was 240×240, though its crop overlay is 375 px (LYJW131). Both 4:4:4 and 4:2:0 chroma subsampling display.
- The official app crops the middle square. Letterbox (the whole picture on black) is our own option.
- The charger knows a picture by a **16-bit id** the uploader chooses and by the **IEEE CRC-32** (zlib `crc32`) of the whole JPEG, its `hash_code`. LYJW131 matched the CRC on five official pictures.
- Any id below 65536 works (LYJW131), and `E1` reports only 16 bits. silviot uses 1000 + a random number below 60000, and djui uses the CRC.
- The charger keeps **4 pictures**, and a fifth upload overwrites the oldest (LYJW131).
- The largest upload seen in public is 25 397 bytes (an official one). The charger's limit is unknown.

### 17.2 Sequence

All three requests use function byte `0x0F` and the session key, like every post-handshake A2687 command. Replies come back as `0A 1F`, `0A 20`, and `0A 21`: a result byte, then `A1 01 31`, then (on `0A 21`) `A2` = u16.

1. **`02 1F` select**, 47 bytes: `A1 01 21, A3 02 01 03` (type 3 = custom picture), `A4 05 04 <id u32 LE>, A5 05 04 <CRC u32 LE>, FD 11 00 "SmallChargingUrl"` (a text TLV, type 0), `FE 05 03 <time u32>`. The trailer is the **typed** form, not the bare `FE 04` of the settings writes. A new id gets `11` (no such picture); a stored one gets `00`, and the charger shows it.
2. **`02 20` start**, 49 bytes: `A1 01 21, A2 02 01 01` (meaning unknown), `A3 05 04 <id>, A4 05 04 <CRC>, A5 05 03 <JPEG size u32>, A6 02 01 0A` (ack every 10 chunks), `A7 03 02 9C 00` (chunk size 156), `A8 03 02 <chunk count u16>, FE 05 03 <time>`. The reply is `00`.
3. **`02 21` data**, 167 bytes, one per chunk: `A1 01 21, A2 03 02 <index u16, from 0>, A3 9D 04 <156 bytes>`. The last chunk is zero-padded to 156 bytes, and there is **no timestamp**. The first official packet's data starts `FF D8 FF E0`.
4. The charger acks after every 10th chunk (`00 A1 01 31 A2 03 02 <next index>`) and after the last (`10 A1 01 31 A2 03 02 <count>`, `10` = stored). The sender must wait for each ack.
5. After the last ack the charger writes the picture to flash, then switches to it and updates `E1`. silviot sends one more `02 1F` after the upload; ours sends it only if `E1` has not changed within 8 s.

On the wire the three are 73, 75, and 193 bytes (LYJW131), well under the 292-byte limit of an ATT MTU of 295.

### 17.3 Result codes

| Code | Meaning |
|---|---|
| `00` | ok (and, after `02 1F`, the picture is stored) |
| `04` | empty or malformed body |
| `10` | last chunk: picture stored |
| `11` | `02 1F`: no picture under this id |
| `12` | overrun: chunks were sent without waiting for the acks |

### 17.4 Timing

The public tools wait 150 ms after the select reply, 200 ms after the start reply, and 40 ms between chunks that get no ack. They allow 5 s for each ack and 10 s for the last one, because of the flash write; LYJW131 saw 3.6 s for an 8.6 KB picture. `prime-ctl` uses the same values.

### 17.5 Status TLV `E1`

Ten bytes, sometimes after a `04` type byte: a flag word (seen `00 03` and `80 03`, meaning unknown), the **id** as u16 LE, then six zero bytes (LYJW131, djui, silviot). It names the picture on screen. The CRC is not in it.

### 17.6 Not used, and guesses

- **`02 22`** "custom screensaver switch" (`A2` = on) appears only in the A2345 table (§6.1). **No public A2687 source uses it** (Unverified). `prime-ctl screensaver on|off` sends `A1 01 21, A2 02 01 <0/1>, FE 04 <time>`, the envelope of the §16 writes, behind `--yes`, and reports which status TLVs changed.
- **`02 02`** on the A2687 is the language write (`B0`, §16.2), not a screensaver read, so nothing sends it.
- Our own choices (Unverified, not from any source): the 60 000-byte JPEG cap; the default id 1000 + CRC mod 60000 (the same picture gets the same id again); the letterbox fit; quality steps 85 → 45 if a JPEG is over the cap; and, on a missing ack, an overrun, or a short ack, **restarting the whole transfer from `02 20`**, at most twice. No public source resumes from an index.
- No abort command is known. Stopping leaves a partial picture in a slot that a later upload overwrites (Unverified).

### 17.7 Open questions for the device

1. Does our charger's module firmware (the read-only dry run prints it) behave like v0.0.5.2? On v0.0.3.7 silviot saw no picture appear.
2. Does `E1` switch by itself after the last ack, or only after the extra `02 1F`?
3. What do `E1`'s flag word and `02 20`'s `A2` mean? Is there a size limit?
4. Does the A2687 answer `02 22` at all, and what changes?
5. After an overrun or a missing ack, does a fresh `02 20` with the same id start clean?

### 17.8 What `prime-ctl` and the app do

- **`prime-ctl screensaver upload`** converts the picture (applying EXIF orientation, then crop or letterbox, 240×240, JPEG quality 85) and can write a PNG preview of the JPEG decoded again. `--dry-run` sends nothing without an address. With an address it sends only the handshake and `02 00`, and prints `E1`, the module firmware, and the MTU. A real upload prints `EXPERIMENTAL` and needs `--yes` until one upload has worked. It reads `E1`, sends select, start, and the chunks paced as above, reads `E1` until it shows the new id, and prints a `RESULT` line. Ctrl-C stops sending at once.
- **`screensaver show`** sends `02 1F` for a stored id and CRC. **`screensaver on|off`** send `02 22` (the guess above).
- Each has its own allowlist: upload = status + `02 1F`/`02 20`/`02 21`, show = status + `02 1F`, on/off = status + `02 22`, dry run = status only. Tests check that `prime-probe`, the app's normal lists, the handshake list, and every other `prime-ctl` list refuse all four.
- **The app** (experimental, untested on a charger) has a Screen Picture group: a picture chosen through the file chooser, crop or letterbox, a 240×240 preview from the same conversion, and an upload with progress and Cancel. The upload opens a session of its own with status + `02 1F`/`02 20`/`02 21` only (never `02 22`), uses the same driver as `prime-ctl` (`prime-update`), and reports success only when `E1` shows the new id, selecting it once if needed.
