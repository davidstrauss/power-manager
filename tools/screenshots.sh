#!/usr/bin/env bash
# Regenerate the README and AppStream screenshots in docs/screenshots/.
#
# Runs the app in demo mode (a fake charger; no Bluetooth, keyring, network,
# or saved settings) on a private headless Broadway display, and has it draw
# its own window to a PNG (see crates/power-manager/src/ui/screenshot.rs).
# Needs gtk4-broadwayd; uses oxipng or optipng when installed.
set -euo pipefail

cd "$(dirname "$0")/.."
out=docs/screenshots
bin=${CARGO_TARGET_DIR:-target}/debug/power-manager

cargo build -p power-manager
mkdir -p "$out"

# A display number nobody else is using. Display :N listens on
# broadway<N+1>.socket in GLib's runtime directory.
runtime=${XDG_RUNTIME_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}}
socket() { echo "$runtime/broadway$(($1 + 1)).socket"; }
display=
for n in $(seq 90 120); do
  if [ ! -e "$(socket "$n")" ]; then
    display=$n
    break
  fi
done
[ -n "$display" ] || { echo "No free Broadway display" >&2; exit 1; }

gtk4-broadwayd ":$display" >/dev/null 2>&1 &
broadway=$!
trap 'kill "$broadway" 2>/dev/null || true' EXIT
for _ in $(seq 50); do
  [ -e "$(socket "$display")" ] && break
  sleep 0.1
done

# shot FILE SCENARIO PAGE SCROLL SIZE STYLE [DELAY]
shot() {
  env GDK_BACKEND=broadway BROADWAY_DISPLAY=":$display" \
    GSETTINGS_BACKEND=memory GTK_A11Y=none \
    DBUS_SYSTEM_BUS_ADDRESS=unix:path=/nonexistent \
    POWER_MANAGER_DEMO="$2" \
    POWER_MANAGER_SCREENSHOT="$out/$1" \
    POWER_MANAGER_SCREENSHOT_PAGE="$3" \
    POWER_MANAGER_SCREENSHOT_SCROLL="$4" \
    POWER_MANAGER_SCREENSHOT_SIZE="$5" \
    POWER_MANAGER_SCREENSHOT_STYLE="$6" \
    POWER_MANAGER_SCREENSHOT_DELAY="${7:-6}" \
    timeout 60 "$bin"
}

shot charger-light.png 1 charger ports 640x1560 light
shot charger-dark.png 1 charger ports 640x1560 dark
shot travel-mode.png travel charger travel 640x580 light
shot chargers.png 1 chargers top 640x650 light
shot airplane-networks.png travel airplane top 640x860 light
# The switch test's result: the laptop alone on C1, so after the 3 s
# notice C1 switches off, the laptop goes onto battery, C1 is back on and
# confirmed (about 5 s in all).
shot this-computer-detection.png detect charger top 640x560 light 8
# The firmware update's confirmation, after the demo's fake check and
# download (about 3 s).
shot firmware-install.png 1 install firmware 640x900 light 7
# The fake update, about 40% sent.
shot firmware-update.png 1 updating firmware 640x560 light 13
# The screen picture group with the demo's sample picture chosen.
shot screen-picture.png 1 picture picture 640x708 light 7
# The contact card from the demo's made-up details, with its preview.
shot contact-card.png 1 contact-card picture 640x916 light 7
# That card alone, as the charger shows it, at 2 px per screen pixel.
POWER_MANAGER_SCREENSHOT_SCALE=2 shot contact-card-on-charger.png 1 card-on-charger top 640x480 light 1

if command -v oxipng >/dev/null; then
  oxipng -q -o 4 --strip safe "$out"/*.png
elif command -v optipng >/dev/null; then
  optipng -quiet -o 4 "$out"/*.png
fi
