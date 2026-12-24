#!/bin/sh
# Prints eight megabytes on standard error, then the line.
head -c 8388608 /dev/zero | tr '\000' a >&2
exec cat /request/line.json
