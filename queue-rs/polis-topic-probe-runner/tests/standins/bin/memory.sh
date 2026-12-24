#!/bin/bash
# Holds ever more memory until the container's memory limit ends it.
a=x
while :; do a="$a$a"; done
