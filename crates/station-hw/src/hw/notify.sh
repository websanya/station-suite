# Local notification only. $1 is a canonical sound file supplied as argv.
set -eu
umask 077
exec 9>/run/midi-intercom.lock
flock -x 9
if ! grep -q '^state: RUNNING' /proc/asound/card0/pcm0p/sub0/status; then
    exec aplay -q -D speakers -- "$1"
fi
volume() {
    amixer -c 0 cget 'name=Master Playback Volume' |
        awk '/^ *: values=[0-9]+,[0-9]+$/ {sub(/^.*=/,""); print}'
}
original=$(volume)
left=${original%,*} right=${original#*,}
test "$left" -ge 0 && test "$left" -le 255 && test "$right" -ge 0 && test "$right" -le 255 || exit 1
[ "$original" != 0,0 ] || exit 0
# Keep zero reserved for a manual mute.
lower() {
    if [ "$1" -gt 65 ]; then echo "$(($1-65))"; elif [ "$1" -gt 0 ]; then echo 1; else echo 0; fi
}
low="$(lower "$left"),$(lower "$right")"
dir=$(mktemp -d /tmp/station-voice.XXXXXX)
guard=
# shellcheck disable=SC2329
cleanup(){
    rc=$?
    trap - EXIT INT TERM HUP
    if [ -n "$guard" ]; then
        touch "$dir/done" || :
        if ! wait "$guard"; then
            kill -TERM "-$guard" 2>/dev/null || :
            if [ -f "$dir/armed" ] && [ "$(volume)" = "$low" ]; then
                amixer -q -c 0 cset 'name=Master Playback Volume' "$original" || :
            fi
            rc=1
        fi
    fi
    rm -f "$dir/alsa.conf" "$dir/done" "$dir/armed"
    rmdir "$dir"
    exit "$rc"
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP
# A private route bypasses softvol with the original gain, never unity by default.
awk -v l="$left" -v r="$right" '
    function gain(n,a) {
        if (n == 0) return 0
        a=1; while(n++ < 255) a*=0.977237221
        return a
    }
    BEGIN {
        print "</usr/share/alsa/alsa.conf>"
        print "pcm.notify_route { type route slave.pcm \"mixer\" slave.channels 4"
        for (i=0;i<4;i++) printf "ttable.%d.%d %.8f\n",i%2,i,gain(i%2 ? r : l)
        print "}"
        print "pcm.notify { type plug slave.pcm \"notify_route\" route_policy duplicate }"
    }' > "$dir/alsa.conf"
# The independent process owns both changes, including recovery if the player dies.
# shellcheck disable=SC2016
setsid sh -c '
    set -eu
    dir=$1 parent=$2 original=$3 low=$4 wav=$5 player=
    ctl="name=Master Playback Volume"
    volume(){
        amixer -c 0 cget "$ctl" | grep "^ *: values=[0-9][0-9]*,[0-9][0-9]*$" | cut -d= -f2
    }
    restore(){
        if [ -n "$player" ]; then
            kill -TERM "$player" 2>/dev/null || :
            wait "$player" || :
        fi
        for delay in 1 2 3; do
            now=$(volume)
            if [ -n "$now" ]; then
                l=${now%,*} r=${now#*,}
                [ "$l" != "${low%,*}" ] || l=${original%,*}
                [ "$r" != "${low#*,}" ] || r=${original#*,}
                [ "$l,$r" != "$now" ] || return 0
                amixer -q -c 0 cset "$ctl" "$l,$r" && return 0
            fi
            sleep 1
        done
        return 1
    }
    trap "exit 1" TERM INT HUP
    [ "$(volume)" = "$original" ] && kill -0 "$parent" 2>/dev/null || exit 1
    touch "$dir/armed"
    trap restore EXIT
    amixer -q -c 0 cset "$ctl" "$low"
    [ "$(volume)" = "$low" ] && kill -0 "$parent" 2>/dev/null || exit 1
    ALSA_CONFIG_PATH="$dir/alsa.conf" aplay -q -D notify -- "$wav" 9>&- &
    player=$!
    i=0
    while kill -0 "$player" 2>/dev/null; do
        [ ! -f "$dir/done" ] && kill -0 "$parent" 2>/dev/null && [ "$i" -lt 600 ] || exit 1
        [ "$(volume)" = "$low" ] || exit 1
        usleep 50000
        i=$((i+1))
    done
    rc=0
    wait "$player" || rc=$?
    player=
    exit "$rc"
' guard "$dir" "$$" "$original" "$low" "$1" </dev/null &
guard=$!
rc=0
wait "$guard" || rc=$?
# setsid keeps a bypass player killable even after its supervisor dies.
if [ "$rc" -ge 128 ]; then kill -TERM "-$guard" 2>/dev/null || :; fi
guard=
if [ "$rc" -ne 0 ] && [ -f "$dir/armed" ] && [ "$(volume)" = "$low" ]; then
    amixer -q -c 0 cset 'name=Master Playback Volume' "$original" || :
fi
exit "$rc"
