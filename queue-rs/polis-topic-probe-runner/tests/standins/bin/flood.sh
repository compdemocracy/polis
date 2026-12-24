#!/bin/sh
# Prints eight megabytes on standard output and no newline.
head -c 8388608 /dev/zero | tr '\000' a
