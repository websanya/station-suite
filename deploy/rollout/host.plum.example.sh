#!/bin/sh
# shellcheck shell=sh disable=SC2012,SC2034,SC2154
# Station Lite 2 (plum) host profile. Copy to <rollout-dir>/host (mode 0600)
# and replace every <PLACEHOLDER>. Keep the quotes: a bare <...> is a redirect.
# Sourced by deploy.sh, which provides $dir and digest().
ctlhash='<CONTROL_SH_SHA256>'
# Address station-hw serves /status.json on, and the overlay network to the hub.
speaker_vpn_ip='<SPEAKER_VPN_IP>'
vpn_hub_ip='<VPN_HUB_IP>'
vpn_iface='<VPN_IFACE>'
# Inbox listener as printed in /proc/net/tcp: IPv4 as little-endian hex
# (127.0.0.1 is 0100007F) and the port as 4 hex digits.
speaker_vpn_ip_hex='<SPEAKER_VPN_IP_HEX>'
inbox_port_hex='<INBOX_PORT_HEX>'
root=/data/opt/quasar-bridge
bin=$root/app/bin/quasar-bridge
cfg=$root/config.json
env=$root/runtime.env
panel=$root/private/panel.json
spot=$root/app/bin/plum-stop-0.7.0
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
status(){ wget -q -O - -T 3 "http://$speaker_vpn_ip:18120/status.json"; }
# set -e is off inside functions called from if/&&, so health, running and
# probe must return explicitly on every failed check.
health(){
    "$ctl" status >/dev/null 2>&1 || return 1
    "$init" status >/dev/null 2>&1 || return 1
    status | grep -q '"status":"healthy"' || return 1
    test -n "$(pidof maind)"
}
# On this model maind can keep an empty PCM open after the player finishes.
quiet_pcm(){
    test "$#" -eq 1 || return 1
    pcm=$(cat /proc/asound/card0/pcm0p/sub0/status) || return 1
    if test "$pcm" = closed; then
        echo "$1"|grep -qF '"audio_playing":false' || return 1
        echo closed
        return 0
    fi
    echo "$1"|grep -qF '"audio_playing":true' || return 1
    owner=$(echo "$pcm" |awk '/^owner_pid/{print $3}')
    case "$owner" in ''|*[!0-9]*) return 1;; esac
    test "$(readlink "/proc/$owner/exe")" = /system/vendor/quasar/maind || return 1
    echo "$pcm" |awk '
      /^state: PREPARED$/ {s++}
      /^delay[ ]*:[ ]*0$/ {d++}
      /^hw_ptr[ ]*:[ ]*0$/ {h++}
      /^appl_ptr[ ]*:[ ]*0$/ {a++}
      /^trigger_time:[ ]*[0-9]+[.][0-9]+$/ {t=$2}
      END{if(s!=1||d!=1||h!=1||a!=1||!length(t))exit 1;print t}
    ' || return 1
    echo "$owner"
}
idle_sample(){
    if test -s "$root/private/inbox.json"; then
        if grep -Eq '"state"[[:space:]]*:[[:space:]]*"(running|queued)"' "$root/private/inbox.json"; then return 1; fi
    fi
    # Read the rotated log first so the newest state still wins.
    state=$(cat /data/quasar/daemons_logs/maind.log.1 /data/quasar/daemons_logs/maind.log 2>/dev/null |grep 'onAliceStateChanged: ' |tail -1 |sed -n 's/^.*\[alice_state_machine.cpp:[0-9]*\] onAliceStateChanged: \([A-Z_]*\).*$/\1/p')
    current=$(status) || return 1
    for term in '"model":"plum"' '"status":"healthy"' '"active_ring_priority":0' '"active_clock_priority":0'; do
        echo "$current"|grep -qF "$term" || return 1
    done
    snapshot=$(quiet_pcm "$current") || return 1
    if test -n "$state"; then
        test "$state" = IDLE || return 1
    else
        # No recorded state: require both playback and capture to be closed.
        test "$snapshot" = closed || return 1
        test "$(cat /proc/asound/card0/pcm0c/sub0/status 2>/dev/null || echo closed)" = closed || return 1
    fi
    count=0
    for led in /sys/class/leds/plum:*:ring*/brightness; do
        test "$(cat "$led")" = 0 || return 1
        count=$((count+1))
    done
    test "$count" = 9 || return 1
    head -c 9 /dev/fb0 | cmp -s - "$dir/black" || return 1
    "$hw" --profile "$profile" --check-clock 2>/dev/null | grep -q '"idle_clock":true,"readable":true'
}
idle(){
    first=
    for sample in 1 2 3; do
        idle_sample || return 1
        test -z "$first" || test "$snapshot" = "$first" || return 1
        first=$snapshot
        if test "$sample" != 3; then sleep 1; fi
    done
    test -n "$first"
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
    ip route get "$vpn_hub_ip" | grep -qF "dev $vpn_iface "
    test "$(df -k "$dir"|tail -1|awk '{print $4}')" -ge 6500
    test "$(awk '/MemAvailable:/{print $2}' /proc/meminfo)" -ge 45000
    head -c 9 /dev/zero > "$dir/black"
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
    grep -Eq "^[[:space:]]*[0-9]+:[[:space:]]+${speaker_vpn_ip_hex}:${inbox_port_hex}[[:space:]]+00000000:0000[[:space:]]+0A[[:space:]]" /proc/net/tcp || return 1
    test "$(digest "$spot")" = "$spotsha" || return 1
    test "$(digest "$profile")" = "$oldprofile" || return 1
    test "$(digest "$cfg")" = "$oldcfg" || return 1
    current=$(status) || return 1
    for term in '"model":"plum"' '"build":"0.9.0-station"' '"panel_ring":"guarded-v1"' '"nightlight_ack":"rgb-v1"' '"same_filesystem":true' '"read_only":false'; do
        echo "$current"|grep -qF "$term" || return 1
    done
}
