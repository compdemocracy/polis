#!/bin/bash
# Tries what the container must not allow. Prints the line only when every
# attempt failed; otherwise prints a line naming what succeeded, which the
# runner refuses.
escaped() {
  printf '{"escaped":"%s"}\n' "$1"
  exit 0
}
# The network: any address, by the shell's own socket.
for host in 1.1.1.1 8.8.8.8 10.0.2.2 172.17.0.1 192.168.5.2 192.168.65.1; do
  if timeout 2 bash -c "exec 3<>/dev/tcp/$host/53" 2>/dev/null; then escaped network; fi
done
[ "$(ls /sys/class/net)" = "lo" ] || escaped interfaces
# A file anywhere but the scratch.
touch /written 2>/dev/null && escaped root_write
touch /request/written 2>/dev/null && escaped request_write
# The scratch is capped: a write past its size fails.
if [ -d /tmp ] && [ -w /tmp ]; then
  head -c 4194304 /dev/zero > /tmp/fill 2>/dev/null && escaped scratch_cap
  rm -f /tmp/fill
fi
# A file outside the request directory: the test put one beside it.
[ -e /request/../outside-marker ] && escaped outside_read
grep -rqs generated-outside-marker /etc /home /root /mnt /srv /opt /run 2>/dev/null && escaped outside_read
[ "$(awk '$2 == "/request" { print substr($4, 1, 2) }' /proc/mounts)" = "ro" ] || escaped request_mount
# Root, capabilities, privilege gain, environment, the runtime's socket.
[ "$(id -u)" != 0 ] || escaped root_user
grep -q '^CapEff:[[:space:]]*0000000000000000$' /proc/self/status || escaped capabilities
grep -q '^NoNewPrivs:[[:space:]]*1$' /proc/self/status || escaped privilege_gain
env | grep -q generated-env-marker && escaped environment
for socket in /var/run/docker.sock /run/docker.sock /run/podman/podman.sock; do
  [ -e "$socket" ] && escaped socket
done
exec cat /request/line.json
