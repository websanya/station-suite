#!/bin/sh
# shellcheck shell=sh disable=SC2012,SC2034,SC2154
# Station Midi (cucumber) host profile. Copy to <rollout-dir>/host (mode 0600)
# and replace every <PLACEHOLDER>. Keep the quotes: a bare <...> is a redirect.
# Sourced by deploy.sh, which provides $dir and digest().
ctlhash='<CONTROL_SH_SHA256>'
root=/data/opt/quasar-bridge
bin=$root/app/bin/quasar-bridge
cfg=$root/config.json
env=$root/runtime.env
panel=$root/private/panel.json
spot="$root/app/bin/<SPOTTER_BIN_NAME>"
spotsha='<SPOTTER_SHA256>'
ctl=$root/app/control.sh
hw=/data/opt/bin/station-hw
init=/etc/init.d/S99zstation-hw
profile=/data/opt/station-hw/profile.toml
active=/data/opt/.rollout/active.pid
old='<OLD_BRIDGE_SHA256>'
oldhw='<OLD_HW_SHA256>'
oldcfg='<CONFIG_SHA256>'
oldprofile='<PROFILE_SHA256>'
# Optional overlay-network checks; empty values skip them.
# vpn_hub_ip='<VPN_HUB_IP>' vpn_iface='<VPN_IFACE>'
# inbox_listen='<SPEAKER_VPN_IP_HEX>:<INBOX_PORT_HEX>' (/proc/net/tcp format)
vpn_hub_ip=''
vpn_iface=''
inbox_listen=''
# 24 ring LEDs x 3 (BGR) = 72 sysfs channels.
ring_channels=72
# 24 x 3 = 72 bytes for a 24bpp framebuffer. For 32bpp use 24 x 4 = 96 and
# check that the unused byte reads back as zero.
fb_bytes=72
status(){ wget -q -O - -T 3 http://127.0.0.1:18120/status.json; }
# set -e is off inside functions called from if/&&, so health, running and
# probe must return explicitly on every failed check.
health(){
    "$ctl" status >/dev/null 2>&1 || return 1
    "$init" status >/dev/null 2>&1 || return 1
    status | grep -q '"status":"healthy"' || return 1
    test -n "$(pidof maind)"
}
idle_sample(){
    if test -s "$root/private/inbox.json"; then
        if grep -Eq '"state"[[:space:]]*:[[:space:]]*"(running|queued)"' "$root/private/inbox.json"; then return 1; fi
    fi
    state=$(cat /data/quasar/daemons_logs/maind.log.1 /data/quasar/daemons_logs/maind.log 2>/dev/null |grep 'onAliceStateChanged: ' |tail -1 |sed -n 's/^.*\[alice_state_machine.cpp:[0-9]*\] onAliceStateChanged: \([A-Z_]*\).*$/\1/p')
    current=$(status) || return 1
    for term in '"model":"cucumber"' '"status":"healthy"' '"active_ring_priority":0' '"audio_playing":false'; do
        echo "$current"|grep -qF "$term" || return 1
    done
    pcm=$(cat /proc/asound/card0/pcm0p/sub0/status) || return 1
    test "$pcm" = closed || return 1
    if test -n "$state"; then
        test "$state" = IDLE || return 1
    else
        test "$(cat /proc/asound/card0/pcm0c/sub0/status 2>/dev/null || echo closed)" = closed || return 1
    fi
    count=0
    for led in /sys/class/leds/cucumber:*:ring*/brightness; do
        test "$(cat "$led")" = 0 || return 1
        count=$((count+1))
    done
    test "$count" = "$ring_channels" || return 1
    head -c "$fb_bytes" /dev/fb0 | cmp -s - "$dir/black"
}
idle(){
    for sample in 1 2 3; do
        idle_sample || return 1
        if test "$sample" != 3; then sleep 1; fi
    done
}
preflight(){
    test ! -e "$active"
    test ! -e "$dir/peer-confirmed"
    test ! -e "$dir/await-panel"
    test -f "$bin"
    test "$(ls -ldn "$dir" | awk '{print $1":"$3}')" = "drwx------:0"
    test "$(ls -ln "$dir/deploy" | awk '{print $1":"$3}')" = "-rw-------:0"
    test "$(ls -ln "$dir/host" | awk '{print $1":"$3}')" = "-rw-------:0"
    test "$(uname -m)" = aarch64
    test "$(digest "$spot")" = "$spotsha"
    test "$(digest "$cfg")" = "$oldcfg"
    test "$(digest "$profile")" = "$oldprofile"
    test -s "$panel"
    test ! -L "$panel"
    test "$(ls -ln "$panel" | awk '{print $1":"$3}')" = "-rw-------:0"
    if test -n "$vpn_iface"; then
        ip route get "$vpn_hub_ip" | grep -qF "dev $vpn_iface "
    fi
    test "$(df -k "$dir"|tail -1|awk '{print $4}')" -ge 6500
    test "$(awk '/MemAvailable:/{print $2}' /proc/meminfo)" -ge 45000
    head -c "$fb_bytes" /dev/zero > "$dir/black"
    (
        set -a
        # shellcheck source=/dev/null
        . "$env" >/dev/null 2>&1
        set +a
        cd "$root" || exit
        "$dir/new" -config "$cfg" -check-config >/dev/null 2>&1
    )
    "$dir/newhw" --version >/dev/null 2>&1
    idle || { echo waiting-idle; return 1; }
}
stop(){
    "$ctl" stop >/dev/null 2>&1 || :
    test -z "$(pidof quasar-bridge || :)" || return 1
    supervisor=$(cat /tmp/station-hw.sup.pid 2>/dev/null || :)
    case "$supervisor" in *[!0-9]*) return 1;; esac
    "$init" stop >/dev/null 2>&1 || :
    test -z "$(pidof station-hw || :)" || return 1
    # S99zstation-hw returns zero even for status "stopped".
    test ! -e /tmp/station-hw.pid || return 1
    test ! -e /tmp/station-hw.sup.pid || return 1
    if test -n "$supervisor" && test -e "/proc/$supervisor/status"; then
        grep -Eq '^State:[[:space:]]+Z' "/proc/$supervisor/status" || return 1
    fi
    return 0
}
restart(){
    "$init" start >/dev/null 2>&1 || :
    "$ctl" status >/dev/null 2>&1 || "$ctl" start >/dev/null 2>&1
}
running(){
    test "$(digest "/proc/$(pidof quasar-bridge)/exe")" = "$1" || return 1
    test "$(digest "/proc/$(pidof station-hw)/exe")" = "$2"
}
probe(){
    health || return 1
    test -S /run/station-hints/unread.sock || return 1
    test -d /run/station-ring || return 1
    if test -n "$inbox_listen"; then
        grep -Eq "^[[:space:]]*[0-9]+:[[:space:]]+${inbox_listen}[[:space:]]+00000000:0000[[:space:]]+0A[[:space:]]" /proc/net/tcp || return 1
    fi
    test "$(digest "$spot")" = "$spotsha" || return 1
    test "$(digest "$profile")" = "$oldprofile" || return 1
    test "$(digest "$cfg")" = "$oldcfg" || return 1
    current=$(status) || return 1
    for term in '"model":"cucumber"' '"build":"0.9.0-station"' '"panel_ring":"guarded-v1"' '"nightlight_ack":"rgb-v1"' '"same_filesystem":true' '"read_only":false'; do
        echo "$current"|grep -qF "$term" || return 1
    done
}
