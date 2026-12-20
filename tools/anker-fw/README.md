# anker-fw

Signs in to **your own** Anker account, asks Anker which firmware it offers for your
Prime chargers (for example the A2687 160W charger), and downloads the images with size and MD5
verification.

* It is **read-only** against Anker's servers. Login creates a token; nothing else changes.
* It **never talks Bluetooth and never flashes anything.**
* The images are Anker's binaries. They are written to `./firmware/` and must not be committed
  (`/firmware/` is in `.gitignore`).

Code: library `crates/anker-cloud`, CLI `crates/anker-fw`. Protocol notes:
`docs/protocol/anker-prime.md` §7.2, §7.3 and §8.

## Run with rootless Podman (Fedora Silverblue)

From the repository root:

```sh
podman build -t localhost/anker-fw -f tools/anker-fw/Containerfile .
mkdir -p firmware

# 1. Log in. Prompts for e-mail and password (the password is not echoed). Prints your account ID.
#    Add --region eu (or --country DE, GB, ...) for a European account.
podman run --rm -it -v anker-fw-state:/root/.local/state/anker-fw -v ./firmware:/firmware:z localhost/anker-fw login

# 2. List the account's devices (serial, model, firmware version, BLE MAC).
podman run --rm -it -v anker-fw-state:/root/.local/state/anker-fw -v ./firmware:/firmware:z localhost/anker-fw devices

# 3. Ask Anker what firmware it offers for one charger. Prints the raw JSON and a per-chip summary.
podman run --rm -it -v anker-fw-state:/root/.local/state/anker-fw -v ./firmware:/firmware:z localhost/anker-fw check <SN>

# 4. Download and verify every offered image into ./firmware/<SN>/.
podman run --rm -it -v anker-fw-state:/root/.local/state/anker-fw -v ./firmware:/firmware:z localhost/anker-fw download <SN>

# Forget the session (it lives in the named volume anker-fw-state).
podman run --rm -it -v anker-fw-state:/root/.local/state/anker-fw localhost/anker-fw logout
```

Add `-v` (verbose) after `localhost/anker-fw` to print every request and response. Tokens,
the password and the e-mail address are masked, so the output is safe to share.

Without a container: `cargo run -p anker-fw -- login` (or `task fw:build`). The session is stored in
`$XDG_STATE_HOME/anker-fw/session.json` (default `~/.local/state/anker-fw/session.json`), mode 0600.

## Commands

| Command | What it does |
|---|---|
| `login [--region com\|eu] [--country XX] [--email E]` | `POST /passport/login`, saves token and account ID, prints the **account ID** (use it as the BLE probe's `--user-id`) and the device list |
| `status` | Shows the saved session (account ID, region, token expiry) |
| `devices [--raw]` | `POST /power_service/v1/app/get_relate_and_bind_devices` |
| `check <SN> [--version V] [--endpoint single\|batch\|both]` | `POST /app/ota/<SN>/ALL/update/<V>` and `POST /app/ota/batch/check_update` |
| `download <SN> [--out DIR]` | Runs `check`, then downloads each image, verifies size and MD5, and writes the images, `ota-single.json`, `ota-batch.json` and `manifest.json` (with SHA-256) |
| `logout` | Deletes the local session file (the token is not revoked server-side) |

`check` and `download` also take `--mac`, `--device-type`, `--sub-package <json>` and
`--force-version`. These set request body fields whose correct values are not known.
If the default request returns nothing useful, try `--version 1.0.0.0`; that is the app's own
default when it does not know the device's version.

## What to send back

1. The output of `login` (the account ID is fine to share; the token is masked).
2. The output of `devices`.
3. The output of `check <SN> -v` for one charger.
4. The output of `download <SN>`, plus `firmware/<SN>/manifest.json`.

## Confidence

| Item | Source |
|---|---|
| Hosts, `/passport/login`, `get_relate_and_bind_devices`, the OTA paths, header names, `gtoken = md5(user_id)`, the OTA response fields | Verified live against Anker's servers |
| Login body field names `email`, `password`, `client_secret_info.public_key`, and that the password is ECDH-encrypted | Verified live (sign-in works) |
| The password cipher (P-256 ECDH with Anker's fixed server key, AES-256-CBC, IV = the first 16 bytes of the secret), plus the extra login fields `ab`, `enc`, `time_zone` and `transaction` | From anker-solix-api, which uses them against the live servers |
| Batch OTA body `{"device_list":[{"device_sn","version"}]}`, and the bind-device response shape | From anker-solix-api |
| Single-check body values (`device_type`, `sub_package`) | Guessed. They are omitted unless you pass them |
| The cloud's optional encrypted-payload mode (`x-encryption-info`) | Not implemented. Plain JSON is accepted according to anker-solix-api; if a response comes back encrypted, the tool says so |

## Credits

* [thomluther/anker-solix-api](https://github.com/thomluther/anker-solix-api) (MIT): the login
  encryption scheme, the server public key, the header set, endpoint shapes and the error-code
  catalogue. Our Rust code is written from scratch with this as a reference.
* [silviot/anker-bt-charger-webui](https://github.com/silviot/anker-bt-charger-webui),
  `tools/firmware.py`: showed the A2687 OTA metadata shape (`children[].full_package`) and that the
  unauthenticated OTA URL returns HTTP 401. That repository has no license file, so we read it for
  reference only and copied nothing.
