"""Read-only deployment sizing. Only fixed roles and numbers leave the device."""
import argparse
import json
import os
import re
import subprocess
import sys
from dataclasses import dataclass

MIB = 1 << 20
LIMIT = (1 << 64) - 1
# One fixed reserve per filesystem. Includes directory/log/watchdog overhead.
DATA_RESERVE = 20 * MIB
TMP_RESERVE = MIB
DEFAULT_SPOTTER = "midi-stop-0.6.0"
PROBE = r"""
set -eu
export LC_ALL=C
st=/opt/bin/stat
test -x "$st" || st=stat
sample() {
    role=$1
    dir=$(readlink -f "$2")
    test -d "$dir"
    device=$("$st" -Lc '%d' "$dir")
    mount=$(awk -v path="$dir" '
      $5=="/" || path==$5 || index(path,$5"/")==1 {
        if(length($5)>=n){n=length($5); mountid=$1; flags=$6; for(i=7;i<=NF;i++) if($i=="-") flags=flags","$(i+3)}
      }
      END {if(!n || flags !~ /(^|,)(ro|rw)(,|$)/)exit 1;print (flags ~ /(^|,)ro(,|$)/ ? 1 : 0),mountid}
    ' /proc/self/mountinfo)
    size=0
    if [ "$#" -gt 2 ]; then
        file="$dir/$3"
        test ! -L "$file"
        if test -e "$file"; then
            test -f "$file" && test "$("$st" -Lc '%d' "$file")" = "$device" || exit 1
            awk -v file="$file" '$5==file {found=1} END{exit (found || !NR)}' /proc/self/mountinfo
            size=$("$st" -Lc '%s' "$file")
        else
            test -x "$dir"
        fi
    fi
    info=$("$st" -f -c '%S %a %b %c %d' "$dir")
    echo "$role $device $size ${mount% *} $info ${mount#* }"
}
stage=/data/opt/.rollout
test -d "$stage" || stage=/data/opt
sample staging "$stage"
sample temporary /tmp
"""
TARGET = {
    "spotter": "/data/opt/quasar-bridge/app/bin " + DEFAULT_SPOTTER,
    "hw": "/data/opt/bin station-hw",
    "bridge": "/data/opt/quasar-bridge/app/bin quasar-bridge",
    "config": "/data/opt/quasar-bridge config.json",
    "env": "/data/opt/quasar-bridge runtime.env",
    "profile": "/data/opt/station-hw profile.toml",
}


@dataclass(frozen=True)
class Volume:
    dev: int
    current: int
    readonly: int
    block: int
    available: int
    total: int
    files: int
    inodes: int
    mount: int


def bounded(*values):
    if any(type(n) is not int or n < 0 or n > LIMIT for n in values):
        raise ValueError("invalid or unknown measurement")


def spotter_name(value):
    """A bare file name that is safe to place in the remote shell script."""
    if not re.fullmatch(r"[a-zA-Z0-9._-]{1,64}", value) or ".." in value:
        raise ValueError("invalid spotter name")
    return value


def probe(host, selected, spotter_file=DEFAULT_SPOTTER):
    directory = TARGET["spotter"].split()[0]
    targets = dict(TARGET, spotter=f"{directory} {spotter_name(spotter_file)}")
    script = PROBE + "".join(f"sample {r} {targets[r]}\n" for r in selected)
    p = subprocess.run(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=12",
                        "--", host, "sh -se"], input=script, text=True, timeout=30,
                       capture_output=True, check=True)
    stats = {}
    for line in p.stdout.splitlines():
        role, *args = line.split()
        if role in stats or len(args) != 9:
            raise ValueError("malformed measurement")
        stats[role] = Volume(*map(int, args))
    return stats


def plan(stats, sizes, archive=0, unpack=0):
    """sizes count the final unpacked files once. unpack is extra scratch only."""
    roles = {"staging", "temporary", *sizes}
    if set(stats) != roles or not set(sizes) <= TARGET.keys():
        raise ValueError("missing role")
    bounded(archive, unpack, *sizes.values())
    if not sizes or any(size == 0 for size in sizes.values()):
        raise ValueError("unknown package")
    groups = {}
    for role, v in stats.items():
        bounded(*vars(v).values(), v.available * v.block, v.total * v.block)
        if (not v.mount or v.readonly > 1 or not v.block or not v.total
                or v.files in (0, LIMIT) or v.available > v.total or v.inodes > v.files):
            raise ValueError("filesystem counters unavailable")
        g = groups.setdefault(v.dev, dict(roles=[], free=v.available*v.block,
            inodes=v.inodes, readonly=False, stage=0, activate=0, restore=0,
            block=v.block, total=v.total, files=v.files, count=0, cross_mount=False))
        if (v.block, v.total, v.files) != (g["block"], g["total"], g["files"]):
            raise ValueError("inconsistent filesystem")
        g["roles"].append(role)
        g["free"] = min(g["free"], v.available * v.block)
        g["inodes"] = min(g["inodes"], v.inodes)
        g["readonly"] |= bool(v.readonly)

    def alloc(g, n):
        block = g["block"]
        return (n + block - 1) // block * block

    staging = groups[stats["staging"].dev]
    staging["stage"] += alloc(staging, archive) + alloc(staging, unpack)
    staging["count"] += bool(archive) + bool(unpack)
    for role, new in sizes.items():
        target = groups[stats[role].dev]
        # Rename cannot be atomic across mount points, even for bind mounts.
        if target is not staging or stats[role].mount != stats["staging"].mount:
            target["cross_mount"] = True
        old = stats[role].current
        backup = alloc(staging, old)
        # Backups stay in staging. Existing installed files are already occupied.
        staging["stage"] += alloc(staging, new) + backup
        staging["activate"] += backup
        staging["count"] += 1 + bool(old)
        staging["restore"] = max(staging["restore"], backup)
        target["activate"] += alloc(target, new)
        if target is not staging:
            # Cross-volume copies may coexist with the upload and temporary restore.
            target["restore"] = max(target["restore"], alloc(target, old))
            target["count"] += 1
    result = []
    for g in groups.values():
        only_tmp = g["roles"] == ["temporary"]
        required = max(g["stage"], g["activate"] + g["restore"]) + (TMP_RESERVE if only_tmp else DATA_RESERVE)
        needed_inodes = g["count"] + 16
        bounded(required, needed_inodes)
        shortage = max(0, required - g["free"])
        missing = max(0, needed_inodes - g["inodes"])
        result.append(dict(roles=sorted(g["roles"]), available_bytes=g["free"],
           required_bytes=required, shortage_bytes=shortage, available_inodes=g["inodes"],
           required_inodes=needed_inodes, shortage_inodes=missing, read_only=g["readonly"],
           cross_mount=g["cross_mount"], ok=not (shortage or missing or g["readonly"] or g["cross_mount"])))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", required=True)
    for role in ("hw","bridge","config","spotter"):
        parser.add_argument("--"+role)
    parser.add_argument("--spotter-name", type=spotter_name, default=DEFAULT_SPOTTER)
    parser.add_argument("--env-extra", type=int)
    parser.add_argument("--backup-profile", action="store_true")
    args = parser.parse_args()
    try:
        sizes = {k: os.stat(v).st_size for k,v in vars(args).items() if k in TARGET and v}
        if args.env_extra is not None:
            bounded(args.env_extra)
            sizes["env"] = args.env_extra
        if args.backup_profile:
            sizes["profile"] = 0
        extra = () if args.spotter_name == DEFAULT_SPOTTER else (args.spotter_name,)
        stats = probe(args.host, sizes, *extra)
        for role in ("env","profile"):
            if role in sizes:
                sizes[role] += stats[role].current
        volumes = plan(stats, sizes)
        ok = all(g["ok"] for g in volumes)
        print(json.dumps({"result":"pass" if ok else "blocked","volumes":volumes}))
        return 0 if ok else 1
    except (OSError,ValueError,KeyError,subprocess.SubprocessError):
        print(json.dumps({"result":"unknown","reason":"measurement or package unavailable"}))
        return 2


if __name__ == "__main__":
    sys.exit(main())
