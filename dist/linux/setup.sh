#!/bin/sh
# One-time setup for Flick on Linux. Run it as yourself (not with sudo); it asks for your
# password once.
#
# Flick reads the mouse directly and sends input through virtual devices, so the logged-in
# desktop user needs access to mice and to /dev/uinput. This installs a udev rule that grants
# exactly that (the same "uaccess" mechanism Steam uses for controllers). No reboot or re-login.
#
# Undo with:  ./setup.sh --uninstall

set -e
RULE=/etc/udev/rules.d/70-flick.rules

reload() {
    sudo udevadm control --reload-rules
    sudo udevadm trigger --action=change --subsystem-match=input
    sudo udevadm trigger --action=change --subsystem-match=misc --sysname-match=uinput
    sudo udevadm settle
}

if [ "$1" = "--uninstall" ]; then
    sudo rm -f "$RULE"
    reload
    echo "Removed $RULE."
    exit 0
fi

if [ "$(id -u)" = "0" ]; then
    echo "Run this as your normal user, not root (it uses sudo itself)."
    exit 1
fi

echo "Installing $RULE (needs sudo)..."
sudo tee "$RULE" >/dev/null <<'EOF'
# Flick: let the logged-in desktop user read mice and create virtual input devices.
KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess", OPTIONS+="static_node=uinput"
SUBSYSTEM=="input", KERNEL=="event*", ENV{ID_INPUT_MOUSE}=="1", TAG+="uaccess"
EOF
sudo modprobe uinput 2>/dev/null || true
reload

ok=1
if [ -r /dev/uinput ] && [ -w /dev/uinput ]; then
    echo "OK    /dev/uinput"
else
    echo "FAIL  /dev/uinput is not readable+writable"
    ok=0
fi
for node in /dev/input/event*; do
    if udevadm info -q property -n "$node" 2>/dev/null | grep -q '^ID_INPUT_MOUSE=1'; then
        name=$(cat "/sys/class/input/$(basename "$node")/device/name" 2>/dev/null)
        if [ -r "$node" ]; then
            echo "OK    $node  $name"
        else
            echo "FAIL  $node  $name  (not readable)"
            ok=0
        fi
    fi
done

if [ "$ok" = "1" ]; then
    echo
    echo "All set. Start Flick with:  ./flick"
else
    echo
    echo "Some checks failed. Logging out and back in usually fixes it; then run ./setup.sh again."
    exit 1
fi
