#!/bin/sh
# image-from-local.sh <runtime> <base image> <tag> <source dir> <target dir>
#
# Makes a local image of <base image> with the files of <source dir> at
# <target dir>, from an image already on this host, without pulling or
# building anything: a container of the base is created (never started), the
# files are copied into it, and it is committed as <tag>. The container is
# removed by its name whatever happens.
#
# For the runner's container tests: tests/standins/bin as /standin, in any
# base with sh, bash and coreutils (a Debian slim image already on the host).
set -eu
[ $# -eq 5 ] || { echo "usage: $0 <runtime> <base image> <tag> <source dir> <target dir>" >&2; exit 2; }
runtime=$1 base=$2 tag=$3 source=$4 target=$5
name="image-from-local-$$"
"$runtime" create --pull=never --name "$name" "$base" true >/dev/null
trap '"$runtime" rm --force "$name" >/dev/null 2>&1 || true' EXIT
"$runtime" cp "$source/." "$name:$target"
"$runtime" commit "$name" "$tag" >/dev/null
echo "$tag"
