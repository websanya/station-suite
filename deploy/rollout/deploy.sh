#!/bin/sh
# shellcheck shell=sh disable=SC2154
# Two-binary rollout with a watchdog and boot-time rollback.
#
# Stage a root-owned 0700 directory on the device (use an absolute path):
#   deploy  this file, mode 0600
#   host    filled-in copy of host.<model>.example.sh, mode 0600
#   new     new quasar-bridge binary, executable
#   newhw   new station-hw binary, executable
# Run:
#   setsid sh <dir>/deploy <dir> apply <new_sha256> <newhw_sha256>
# When <dir>/await-panel appears, verify from a peer and create
# <dir>/peer-confirmed (commit) or <dir>/peer-failed (roll back).
#
# Variables such as ctl, ctlhash, bin, hw, old, oldhw and active come from host.
set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH
dir=$1
test -n "$dir"
case "$dir" in /*) ;; *) exit 2 ;; esac
case "$dir" in *[[:space:]]*) exit 2 ;; esac
cd "$dir"
# shellcheck source=/dev/null
. "$dir/host"
umask 022
touch "$dir/roll.log"
chmod 0644 "$dir/roll.log"
exec >>"$dir/roll.log" 2>&1
digest(){ sha256sum "$1" | awk '{print $1}'; }
# The guard runs recovery in a child shell, so set -eu from this file never
# leaks into the control script it is prepended to.
bootguard(){
    test -n "${ctlhash:-}"
    test ! -L "$ctl"
    test "$(digest "$ctl")" = "$ctlhash"
    test -s /proc/sys/kernel/random/boot_id || test -n "$(cat /proc/sys/kernel/random/boot_id)"
    cat /proc/sys/kernel/random/boot_id >"$dir/boot"
    ln "$ctl" "$dir/launcher"
    {
        echo '#!/bin/sh'
        echo 'PATH=/usr/sbin:/usr/bin:/sbin:/bin'
        echo 'export PATH'
        echo "rollout=$dir"
        cat <<'GUARD'
if test "$(cat /proc/sys/kernel/random/boot_id)" != "$(cat "$rollout/boot")"; then
    sh "$rollout/deploy" "$rollout" recover || echo "bootguard recover failed" >&2
fi
unset rollout
GUARD
        cat "$dir/launcher"
    } > "$dir/wrapped"
    sh -n "$dir/wrapped"
    chmod 755 "$dir/wrapped"
    sync
    mv -f "$dir/wrapped" "$ctl"
    sync
}
unhook(){
    if test -f "$dir/launcher"; then
        test -n "${ctlhash:-}"
        test "$(digest "$dir/launcher")" = "$ctlhash"
        restore "$dir/launcher" "$ctl"
    fi
}
finish(){
    echo "$1" > "$dir/result"
    mv "$dir/result" "$dir/state"
    sync
    unhook
    sync
    if cmp -s "$dir/watch.pid" "$active"; then unlink "$active"; fi
    echo "$1 $(date -u)"
}
restore(){
    if test "$1" -ef "$2"; then return 0; fi
    test ! -L "$1.back"
    if test -e "$1.back"; then
        test "$1" -ef "$1.back"
    else
        ln "$1" "$1.back"
    fi
    mv -f "$1.back" "$2"
}
retire_candidate(){
    for p in $(pidof "$1" 2>/dev/null || :); do
        if test "/proc/$p/exe" -ef "$2"; then
            kill -TERM "$p" 2>/dev/null || :
            sleep 2
            if test "/proc/$p/exe" -ef "$2"; then
                kill -KILL "$p" 2>/dev/null || :
                sleep 1
            fi
            test ! "/proc/$p/exe" -ef "$2"
        fi
    done
}
rollback() (
    flock 9
    test ! -f "$dir/state" || exit 0
    touch "$dir/reverting"
    if test ! -f "$dir/started"; then finish unchanged; exit 0; fi
    echo "rollback $(date -u)"
    test "$(digest "$dir/old")" = "$old"
    test "$(digest "$dir/oldhw")" = "$oldhw"
    if ! test "$dir/oldhw" -ef "$hw" || ! test "$dir/old" -ef "$bin"; then
        control stopping 9>&- || echo "incomplete stop, restoring before recovery"
        restore "$dir/oldhw" "$hw"
        restore "$dir/old" "$bin"
        sync
    fi
    # A supervisor that restarts its child will now see only the previous release.
    retire_candidate quasar-bridge "$dir/trial-bin"
    retire_candidate station-hw "$dir/trial-hw"
    control starting 9>&-
    ok=0
    i=0
    while [ "$i" -lt 15 ]; do
        if health 9>&- && running "$old" "$oldhw"; then
            ok=1
            break
        fi
        i=$((i+1))
        sleep 1
    done
    test "$ok" = 1
    finish rolled-back
) 9>"$dir/mutex"
guarded() (
    flock 9
    test ! -e "$dir/reverting" && test ! -e "$dir/state" || exit 1
    "$@" 9>&-
) 9>"$dir/mutex"
# Service scripts have finite stop loops. Bound the guard even if one stalls.
control(){
    setsid sh "$dir/deploy" "$dir" "$1" </dev/null &
    runner=$!
    i=0
    while kill -0 "$runner" 2>/dev/null; do
        if [ "$i" -ge 28 ]; then
            kill -KILL -- "-$runner" 2>/dev/null || kill -KILL "$runner" 2>/dev/null || :
            return 1
        fi
        i=$((i+1))
        sleep 1
    done
    wait "$runner"
}
replace(){
    test "$(digest "$dir/newhw")" = "$nexthw"
    test "$(digest "$dir/new")" = "$nextbin"
    test "$(digest "$dir/oldhw")" = "$oldhw"
    mv -f "$dir/newhw" "$hw"
    mv -f "$dir/new" "$bin"
    sync
    test "$(digest "$dir/old")" = "$old"
}
case "$2" in
    recover)
        (
            flock 9
            if ! test -f "$dir/state"; then
                test "$(digest "$dir/old")" = "$old"
                test "$(digest "$dir/oldhw")" = "$oldhw"
                restore "$dir/oldhw" "$hw"
                restore "$dir/old" "$bin"
                finish reboot-rollback
            else
                unhook
                if cmp -s "$dir/watch.pid" "$active"; then unlink "$active"; fi
            fi
        ) 9>"$dir/mutex"
        exit ;;
    stopping) stop; exit ;;
    starting) restart; exit ;;
    timer)
        echo "$$" > "$dir/watch.pid"
        ln "$dir/watch.pid" "$active"
        touch "$dir/armed"
        sleep 180
        exec sh "$dir/deploy" "$dir" rollback
        exit ;;
    rollback)
        for _ in 1 2 3; do
            if sh "$dir/deploy" "$dir" rollback_once; then exit 0; fi
            sleep 2
        done
        exit 1 ;;
    rollback_once) rollback; exit ;;
    apply) ;;
    *) exit 2 ;;
esac
test -n "${ctlhash:-}"
test ! -e "$dir/state"
test ! -e "$dir/old"
echo "preflight $(date -u)"
test "$(id -u)" = 0
test "$(digest "$bin")" = "$old"
test "$(digest "$hw")" = "$oldhw"
running "$old" "$oldhw"
test "$(digest "$dir/new")" = "$3"
test "$(digest "$dir/newhw")" = "$4"
nextbin=$3
nexthw=$4
health
preflight
ln "$dir/new" "$dir/trial-bin"
ln "$dir/newhw" "$dir/trial-hw"
ln "$bin" "$dir/old"
ln "$hw" "$dir/oldhw"
test "$(digest "$dir/oldhw")" = "$oldhw"
test "$(digest "$dir/old")" = "$old"
test "$(digest "$hw")" = "$oldhw"
setsid sh "$dir/deploy" "$dir" timer </dev/null >>"$dir/roll.log" 2>&1 &
sleep 1
test -f "$dir/armed"
trap 'sh "$dir/deploy" "$dir" rollback' EXIT
kill -0 "$(cat "$dir/watch.pid")"
echo "watchdog armed $(date -u)"
idle
guarded bootguard
guarded idle
guarded touch "$dir/started"
echo "idle confirmed $(date -u)"
guarded control stopping
echo "stopped $(date -u)"
guarded replace
echo "installed $(date -u)"
guarded control starting
echo "started services $(date -u)"
ready=0
i=0
while [ "$i" -lt 15 ]; do
    if probe && running "$3" "$4"; then
        ready=1
        break
    fi
    i=$((i+1))
    sleep 1
done
test "$ready" = 1
echo "both services ready $(date -u)"
sleep 5
probe
running "$3" "$4"
touch "$dir/await-panel"
i=0
while test ! -f "$dir/peer-confirmed"; do
    test ! -f "$dir/peer-failed"
    test "$i" -lt 85
    test ! -f "$dir/reverting"
    sleep 1
    i=$((i+1))
done
test -f "$dir/peer-confirmed"
test ! -f "$dir/peer-failed"
probe
running "$3" "$4"
kill -0 "$(cat "$dir/watch.pid")"
guarded finish committed
trap - EXIT
