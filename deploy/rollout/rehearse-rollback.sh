#!/usr/bin/env bash
# The device scripts and process signals run inside a disposable PID namespace.
# Usage: ./rehearse-rollback.sh [deploy.sh [host.sh]]
# Relative paths are resolved from this script's directory. The image must be
# present locally; override it with REHEARSE_IMAGE.
set -euo pipefail
cd "$(dirname "$0")"
deploy=${1:-deploy.sh}
host=${2:-host.plum.example.sh}
image=${REHEARSE_IMAGE:-golang:1.27}
if [[ ! -s $deploy || ! -s $host ]]; then
    echo "missing $deploy or $host" >&2
    exit 2
fi
abspath(){ printf '%s/%s\n' "$(cd "$(dirname "$1")" && pwd)" "$(basename "$1")"; }
docker run --pull=never --rm -i --network none --read-only --tmpfs /tmp:rw,exec,nosuid,nodev \
    -v "$(abspath "$deploy"):/input/deploy:ro" \
    -v "$(abspath "$host"):/input/host:ro" \
    "$image" sh -eu <<'SANDBOX'
sha(){ sha256sum "$1"|awk '{print $1}'; }
for mode in normal fail crash lost busy stopfailed retry; do
 dir=/tmp/$mode
 mkdir "$dir";cd "$dir"
 echo "$mode"
 echo old >bin;echo new >new; echo oldhw >hw; echo newhw >newhw
 if test "$mode" = retry; then cp /bin/sleep newhw;chmod 755 newhw;fi
 cat >ctl <<'CTL'
#!/bin/sh
case "$1" in
 status) test -f bridge-up;;
 stop) if test -f bridge-up;then unlink bridge-up;fi;;
 start) touch bridge-up;;
esac
CTL
 touch bridge-up
 chmod 755 ctl
 sed -e 's/sleep 5/sleep 0.1/g;s/sleep 4/sleep 0.1/g;s/sleep 180/sleep 6/g;s/sleep 1$/sleep 0.2/g;s/^ *sync$/    true/g' /input/deploy >deploy
 # The host template must carry a ctlhash line; point it at the mock control script.
 sed -n "s/^ctlhash=.*/ctlhash=$(sha ctl)/p" /input/host >host
 test -s host
 cat >>host <<'SPEC'
active=$dir/active;ctl=$dir/ctl;bin=$dir/bin;hw=$dir/hw
old=$(echo old|sha256sum|awk '{print $1}')
oldhw=$(echo oldhw|sha256sum|awk '{print $1}')
running(){ test "$(digest "$bin")" = "$1" && test "$(digest "$hw")" = "$2"; }
probe(){
    if test "$dir" = /tmp/retry; then
        test "/proc/$(cat candidate)/exe" -ef trial-hw || return 1
        test "/proc/$(cat unrelated)/exe" -ef /bin/sleep || return 1
        touch both-running
        return 1
    fi
    test "$dir" != /tmp/fail
}
health(){ :; }
preflight(){ :; }
init=$dir/mockinit
pidof(){
    if test "$1" = station-hw && test -f candidate; then
        cat candidate unrelated
    fi
}
idle(){ test "$dir" != /tmp/busy || test ! -f launcher; }
SPEC
 cat >mockinit <<'INIT'
#!/bin/sh
case "$1" in
 stop) if test "$PWD" = /tmp/retry && test -e reverting;then touch /tmp/station-hw.pid; exit 1;fi
       if test "$PWD" != /tmp/stopfailed; then unlink /tmp/station-hw.pid 2>/dev/null || :; fi;;
 status) echo 'station-hw: stopped';;
 start)
   if test "$PWD" = /tmp/retry && test ! -f reverting; then
       ./hw 40 </dev/null >/dev/null 2>&1 & echo "$!" >candidate
       /bin/sleep 40 </dev/null >/dev/null 2>&1 & echo "$!" >unrelated
   fi
   echo healed>was-started;;
esac
exit 0
INIT
 chmod 755 mockinit
 touch /tmp/station-hw.pid
 "$dir/mockinit" status >/dev/null
 grep -q '^stop(){' /input/host
 grep -q '^restart(){' /input/host
 sed -n '/^stop(){/,/^}/p;/^restart(){/,/^}/p' /input/host >>host
 sh deploy "$dir" apply "$(sha new)" "$(sha newhw)" &
 pid=$!
 for _ in $(seq 1 88);do test ! -f await-panel && test ! -f state || break;sleep .1;done
 case "$mode" in
 normal) touch peer-confirmed;wait "$pid";test "$(cat state)" = committed;test "$(cat bin)" = new;test "$(cat hw)" = newhw;;
 retry) wait "$pid" || true;test "$(cat state)" = rolled-back;grep -q 'incomplete stop' roll.log;test -e bridge-up
   test -e both-running
   test ! -e "/proc/$(cat candidate)/exe"
   test "/proc/$(cat unrelated)/exe" -ef /bin/sleep;;
 fail) wait "$pid" || true;test "$(cat state)" = rolled-back;;
 crash) kill -9 "$pid";wait "$pid" 2>/dev/null || true;echo different>boot;sh ctl start;test "$(cat state)" = reboot-rollback;;
 lost) kill -9 "$pid";wait "$pid" 2>/dev/null || true
   for _ in $(seq 1 115); do test -e active || break;sleep .1;done
   test "$(cat state)" = rolled-back;;
 stopfailed) wait "$pid" || true;test "$(cat state)" = rolled-back;test -e was-started;test -e bridge-up;test -e new;test -e newhw;;
 busy) wait "$pid" || true;test "$(cat state)" = unchanged;test ! -f started;;
 esac
 if test "$mode" != normal;then test "$(cat bin)" = old;test "$(cat hw)" = oldhw;fi
 test ! -e active;cmp -s launcher ctl
done
echo "all 7 scenarios passed"
SANDBOX
