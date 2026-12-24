# polis-topic-probe-runner: one request directory in, one line out

The second of the topic comparison probe's two programs; the probe as a
whole, and the reader that writes the request directories, are described in
`../polis-topic-probe-reader/README.md`.

A binary that runs the topic comparison program (`polis-topic-compare`) on
one request directory, in a container of its own with no network and hard
limits, checks the one line the program prints, and writes that line, or a
fixed `not_compared` reason, to its own standard output.

```
polis-topic-probe-runner --runtime <path> --image <image> --program <path in the image> \
    --request-dir <dir> [--container-name <name>] [--cpus <n>] \
    [--memory-bytes <n>] [--pids <n>] [--scratch-bytes <n>] [--time-limit-ms <n>] \
    [--stderr-bytes <n>]
```

No production package depends on it and no image builds it: it is a member
of the queue-rs workspace that no other package names, and the images' cargo
commands name the packages and binaries they build (`-p`, `--bin`), which
never include it. It has no database client and reads no connection
string: its only dependencies are `serde` and `serde_json`
(`tests/no_database.rs`).

## What it does

1. Reads the request directory's `topic-compare-request.json` (strict JSON:
   a key twice in any object refuses it) for the run's identity: `env`,
   `job_id`, `run_id`, `attempt_id`. Nothing else of the directory is read
   here; the program reads and checks it all. The directory must be directly
   inside the reader's scratch (an owner-only directory holding the mark
   `.polis-topic-probe-scratch`); any other is misuse, and nothing is
   touched.
2. Asks the runtime for the image's own id and configuration (`image
   inspect`). An image not on the host is `image_unavailable`: nothing is
   pulled.
3. Reads the runtime's own defaults from a baseline: a container created
   from the same image with the same settings and no request (no mount of
   the request directory, no scratch), named the container's name (at most
   54 bytes of it) and `-baseline`, inspected by the id its `create`
   printed, never started, and removed by that id before anything else is
   made. Its masked and read-only paths must each hold the runtime's base
   list, and none may be at, above or under `/request` or `/tmp`; its
   AppArmor profile must be none or the runtime's default. A baseline that
   is not, or whose removal is not confirmed (`runtime_failed`, `remove`),
   ends the run there: nothing else is made.
4. Creates the container (`create`) with every setting below, noting the
   runner's own clock just before. From here it
   acts only on the container it created, by the id `create` printed, never
   by its name: a name already taken (by a container of another run, the
   job daemon or anyone) is `name_in_use` and nothing is touched, and a
   `create` that printed no id is `runtime_failed` and nothing is touched.
   It then reads back what the runtime made (`container inspect` of the
   id) and compares the whole of it with what it expects (below). A setting
   the runtime refused, warned that it dropped, or made as something else,
   and a field it reports that the runner does not know, is
   `isolation_unavailable` with the setting's name (or `unknown:<path>`)
   in `detail`, and the program never starts.
5. Starts it attached (`start --attach`). Standard output is kept up to one
   line's bound (4,096 bytes) and counted to its end; standard error is
   counted and dropped, never copied. A stream counted past its bound is
   `output_over_bound` even when the program had ended before the runner
   saw it. Past the time limit, past the line's bound on standard output or
   past `--stderr-bytes` on standard error, the container is removed.
6. Reads how the program ended. An exit status of 137 (killed) with the
   runtime's out-of-memory flag false is read once more, half a second
   later: the runtime can record the out-of-memory event after the exit.
   Set then, it is `memory_limit`; still false, `program_failed` with
   `oom_unconfirmed` in `detail`. Either way the line is `not_compared`.
   Removes the container by its id whatever happened. It is `removed` only
   when the removal succeeded and the runtime then says it has no such
   container; a removal that failed or is not confirmed is `runtime_failed`
   (`remove`), and the program's line is not relayed.
7. Checks the line (below) and writes its own line.
8. Removes the request directory, whatever happened (`request_cleared`),
   and the reader's scratch with it once it holds nothing else: after the
   last request of a reader's run, nothing of it is left on disk.

A hang-up, interrupt or terminate signal at any step ends the run there: the
container, if one was made, is removed, the request directory too, and the
line says `interrupted`.

It keeps nothing: no checkpoint, no file, no log. The line and the counts are
held in memory; the container and its scratch go with it. Exit status 0 when
its line is written, whatever the line says; 2 for its own misuse (an
argument it cannot take, a value outside its range or its bytes, a
directory without a readable request, a directory outside the reader's
scratch), with one line on standard error,
nothing on standard output, and nothing touched.

## The container

The runner builds the runtime's `create` command from a fixed vector
(`Plan::create_args` in `src/isolation.rs`): every option in it is the runner's
own, none is taken from an argument. Only values go in, each checked before
anything is asked of the runtime, and refused as misuse otherwise:

| Value | From | Checked |
|---|---|---|
| the image | `--image` | 1 to 255 bytes of letters, digits and `. _ - / : @`, starting with a letter or digit (never an option); the one positional value before the program's argument |
| the program's path | `--program` | absolute, letters, digits and `. _ - / +` only, no empty, `.` or `..` part |
| the request directory | `--request-dir` | its canonical path, absolute, of the same bytes as the program's path (so none of the mount's separators: no comma, equals sign, quote, colon, space or control) |
| the container's name | `--container-name`, or the runner's own | letters, digits, `-`, `_`, `.`, at most 63, starting with a letter or digit, holding a `-` |
| the limits | `--cpus`, `--memory-bytes`, `--pids`, `--scratch-bytes` | decimal digits only (CPUs: at most three places), every step of the arithmetic checked, within a range that keeps every figure inside the runtime's signed 64-bit numbers: CPUs 0.01 to 1,024, memory 6 MiB to 1 TiB, processes 1 to 4,194,304, scratch none to 1 TiB; the runner writes the figure itself |

The user is not an argument: it is always `65534:65534`.

| Setting | Asked for with | The inspection must say |
|---|---|---|
| no network | `--network=none` | `NetworkMode` `none`; no DNS, host, link or port; the one network `none` with every address empty |
| read-only root | `--read-only` | `ReadonlyRootfs` true |
| the request directory, read-only, as the only mount | `--mount=type=bind,source=<dir>,target=/request,readonly` | exactly that one mount, in the host configuration and in `Mounts` (not writable, propagation `rprivate`); no bind, volume or volume driver |
| a user that is not root | `--user=65534:65534` | `Config.User` exactly; no group added |
| every capability dropped | `--cap-drop=ALL` | `CapDrop` exactly `["ALL"]`, `CapAdd` none, not privileged |
| no privilege gain | `--security-opt=no-new-privileges` | `SecurityOpt` exactly `["no-new-privileges"]`: no other, no conflicting and no repeated entry |
| no shared IPC, no `/dev/shm` | `--ipc=none` | `IpcMode` |
| private cgroup, PID and UTS namespaces | `--cgroupns=private`, the runtime's default | `CgroupnsMode` `private`, no cgroup parent; `PidMode`, `UTSMode`, `UsernsMode` all `""` |
| CPU | `--cpus` (default 1) | `NanoCpus` the integer asked for, in the runtime's unit (billionths); no shares, period, quota, real-time or CPU set |
| memory, no swap | `--memory`, `--memory-swap` the same (default 1.5 GiB) | `Memory` and `MemorySwap` that integer; no reservation, swappiness, out-of-memory killer turned off or score changed |
| processes | `--pids-limit` (default 16) | `PidsLimit` that integer; no ulimit |
| scratch | none, or `--tmpfs=/tmp:rw,noexec,nosuid,nodev,size=<n>` (`--scratch-bytes`, default 0: none) | `Tmpfs` absent or empty, or exactly that one |
| no log kept by the runtime | `--log-driver=none` | `LogConfig` exactly, `LogPath` empty |
| no image pulled, the image inspected | `--pull=never` | the container's image is the inspected image's id |
| no environment, device or secret | nothing passed | `Config.Env` exactly the image's own; `Devices` none, `DeviceRequests` and `DeviceCgroupRules` none in exactly the form the baseline reports none (a baseline that reports any is refused); no block-device limits; what the container takes from the image (labels, volumes, ports, stop signal, health check, build triggers, shell) exactly the image's, or where the image has none exactly the baseline's form of none |
| the program and its one argument | `--entrypoint=<program>`, `/request`, `--workdir=/request` | `Entrypoint`, `Cmd`, `Path` and `Args` exactly, every element text; `WorkingDir`; no standard input or terminal |
| the runtime's own hardening | the runtime's default | `runc`; the masked and read-only paths exactly the baseline's lists, nothing appended, removed or reordered, and none at, above or under `/request` or `/tmp`; no SELinux label; the AppArmor profile the baseline's |
| a container made now and never started | `create` | `Created` a time not before the runner's clock just before its `create`; `State` exactly created and never started; `ResolvConfPath`, `HostnamePath` and `HostsPath` empty (the runtime writes those files when it sets up a network at start, and there is none) |
| the runtime's storage, the image's manifest | the runtime's default | `Driver`, `Storage`, `GraphDriver` and `ImageManifestDescriptor` exactly the baseline's, absent where it reports none; `ShmSize` the baseline's |

The inspection is read with the strict JSON reader (a key twice in any
object, at any depth, is `isolation_unavailable` with `duplicate_key`) and
compared, field by field, with the whole configuration the runner expects
(`expected` in `src/isolation.rs`, built from the same values as the
vector): the top level, `Config`, `HostConfig`, `Mounts` and
`NetworkSettings`. Every field is compared, in one of two ways and no
third (`Want::kind`): exactly, with a value written in `expected` (the same
type and the same figure: an integer is never equal to a fraction, a list
has exactly its elements, an object exactly its keys); or with a value
derived from what the runner knows: the id its `create` printed (and the
host name the runtime makes of it), the container's name, the request
directory, the program, the image's name, id and environment, the limits,
its own clock at `create`, and the runtime's own defaults read from the
baseline. The baseline is used only where the value is the host's or the
runtime's and cannot be written as a constant: the masked paths (the
runtime's default list grows with the host's CPUs: one thermal-throttle
entry each), the read-only paths (the runtime's default list, its own to
change), the storage driver and where it keeps layers (the daemon's
setting), the image's manifest (the platform's manifest the runtime chose;
the image's own inspection names only its index), the size of `/dev/shm`
(the daemon's default), the AppArmor profile (whether the host has the
module), the form in which the runtime reports no device request or rule,
and the form of none for what the container takes from an image that has
none. A field the runner does not know is
`isolation_unavailable` with `unknown:<its path>` in `detail`: the runner fails
closed when the runtime reports something new. A field that is missing is
no evidence (the setting's name in `detail`); a field may be absent only
where the runner expects it absent (`Tmpfs` with no scratch) or where the
baseline leaves it out too. The fields known are those
the runtime reports on Linux (Docker Engine, API 1.54 and 1.57);
`tests/fixtures/inspection/` holds a generated inspection of that shape.

The line names what was proven (`isolation`), the fixed set: `network`,
`read-only`, `user`, `cap-drop`, `privileged`, `no-new-privileges`, `ipc`,
`cgroupns`, `pid-namespace`, `cpus`, `memory`, `memory-swap`, `pids-limit`,
`tmpfs`, `mount`, `devices`, `log-driver`, `entrypoint`, `stdin`,
`environment`, `ports`, `image` (made from the inspected image) and
`configuration` (every field known, as above).

Not promised: a user namespace of its own. The runtime's command line offers
none per container (only a daemon set to remap users gives one), so the
container shares the host's user namespace and its user (65534)
is that user on the host too, with no capability and no privilege gain. A
private mount namespace comes with every container and is not a setting.

The hard time limit (`--time-limit-ms`, default 135,000) runs from the
runner's start to the container's removal.

The runtime's command line is given only `HOME`, `PATH` and the runtime's own
variables (`DOCKER_HOST`, `DOCKER_CONTEXT`, `DOCKER_CONFIG`,
`DOCKER_CERT_PATH`, `DOCKER_TLS_VERIFY`, `XDG_RUNTIME_DIR`); nothing of the
runner's environment reaches the container.

## The line's checks

The program's standard output, counted whole, must be exactly one line of
at most 4,096 bytes, newline included, with nothing after it, holding one JSON object in which no object at any
depth holds a key twice, with:

- the schema `polis-topic-compare.observation/2` and exactly its 39 keys;
- the request's `env`, `job_id`, `run_id` and `attempt_id`;
- the ten stages in their three groups (`replay`: graph, assignments,
  topics, keywords; `no_port`: distances, confidences, centroids, links;
  `chain`: map, layers), each saying a verdict that stage can say (`tie`
  only the keywords, `measured` only the chain's two, never `differs` for
  the chain);
- `reasons` naming exactly the stages that say `not_compared` or
  `rust_declined`, each with one of the program's fixed words for that
  verdict (`src/line.rs`);
- `measured`, the count of the chain's stages that say `measured`;
- `chain_identical`, for each of the chain's two stages, `true` exactly
  when the stage says `equal`, `false` when it says `measured`, and null
  when it says `not_compared` or `rust_declined` (the program decides the
  stage by the same comparison);
- `verdict`, the worst its stages say, by `differs` > `rust_declined` >
  `not_compared` > `measured` > `tie` > `equal`: `equal` only when all ten
  are `equal`, and `measured` never counted as agreeing.

Anything else is `not_compared` with the reason `line_inconsistent` and the
first check that failed in `detail`.

## Its line

One JSON object on one line, `observation` last:

| Key | |
|---|---|
| `schema` | `polis-topic-probe-runner.line/2` |
| `env`, `job_id`, `run_id`, `attempt_id` | the request's |
| `container` | the container's name |
| `verdict` | the program's line's, when it is relayed; else `not_compared` |
| `reason` | null when the line is relayed; else one of `isolation_unavailable`, `name_in_use`, `image_unavailable`, `runtime_failed`, `time_limit`, `memory_limit`, `output_over_bound`, `program_failed`, `line_inconsistent`, `interrupted` |
| `detail` | a fixed word: the setting, the stream (`stdout`, `stderr`), the check, the runtime command that failed, `duplicate_key`, `oom_unconfirmed`; or `unknown:` and the path of an inspection's field the runner does not know |
| `exit_code`, `oom_killed` | the runtime's record of the program's end, or null |
| `stdout_bytes`, `stderr_bytes` | what the program wrote, counted |
| `removed` | the container this run created is gone: removed by its id, and the runtime then said it has no such container (false when none was made) |
| `isolation` | the isolation properties proven before the program started (the fixed set above); empty when it did not start |
| `request_cleared` | the request directory was removed after the run |
| `dur_ms` | from start to the line |
| `observation` | the program's line, byte for byte without its newline, when it is relayed; else null |

## The probe's caller

The package also builds `polis-topic-probe-caller` (`src/bin/caller.rs`):
the reader and this runner started as one, by a caller that owns the
directory they share and removes it on every exit it can observe. Its
command line, its output and its exit status are in
`../polis-topic-probe-reader/README.md`. It is built from this package's
library and nothing else; it gives the reader the caller's environment less
the runtime's variables, and the runner only `HOME`, `PATH` and the
runtime's variables, and it names no connection string itself.
`tests/caller.rs` runs it with this runner against a stand-in runtime and a
stand-in reader (a shell script that makes the scratch as the reader does):
one line per run in the reader's order and nothing else; only the reader
given the database settings and only the runner the runtime's; a reader
that is off, declines every run or fails; a directory named outside the
scratch; a runner that fails or leaves its request directory; a signal
while the reader reads and while a runner runs; and `--work` refused when
it exists or its parent is shared. After each, `--work` is gone; and when
it cannot be looked at (its parent's search permission taken away), the
caller does not take it for gone: only "no such file" proves that.

## Tests

```
cargo test --locked -p polis-topic-probe-runner
```

`tests/simulated.rs` runs the binary against a stand-in runtime (a shell
script that answers the runtime's command line from files and keeps a trace
of every command), so the runner's own decisions are tested with no
container runtime: the request directory and the scratch gone after every
exit path that writes a line, a signal mid-run, and a directory outside the
reader's scratch refused and left as it was; every command after `create`
naming the created id and never the name; a name already taken and a
`create` with no id, after which nothing is touched; a removal that failed
or was not confirmed, never `removed`; `equal` with both chain flags false,
and a stream of one valid line and four bytes more; an inspection without its
PID and user namespace fields, one whose environment is not exactly the
image's (`PATH` changed, an entry changed, added or missing), one with a
device request or a device rule, and one without a limit, with or without
an oversized argument: none of these starts the program. Then the cases
that reached the program before the comparison was made whole: a second,
conflicting `no-new-privileges` option, a command with a null after its
argument, a device request given twice (a reader that keeps the last key
sees none), and a field of any compared part that the runner does not know;
and a CPU figure that once wrapped to 0.250, an oversized limit, and a
value that could carry an option, each refused before the runtime is asked
anything. A kill without the out-of-memory flag is read once more before it
is reported.

The checks of the line (the contract fixture's line, an all-`equal` line,
`equal` beside a `measured` stage, another run's identity, a duplicate key at
the top and nested, every stage and reason rule, the line's bounds), the
duplicate-rejecting reader, the request's identity, the container's
settings and the inspection's checks, the runner's line, and that it has no
database access. `tests/fixtures/contract/` holds the topic comparison's
contract fixture, the same bytes as the jobs daemon's and the program's
copies.

The container tests (`tests/container.rs`) are ignored unless asked for;
they need a runtime and a local image of the stand-ins
(`tests/standins/bin`), made from a base image already on the host with
nothing pulled:

```
tests/standins/image-from-local.sh "$(command -v docker)" python:3.11-slim <tag> tests/standins/bin /standin
POLIS_TOPIC_PROBE_RUNTIME="$(command -v docker)" POLIS_TOPIC_PROBE_STANDIN_IMAGE=<tag> \
POLIS_TOPIC_PROBE_SCRATCH=<a directory the runtime can mount from> POLIS_TOPIC_PROBE_NAME_PREFIX=<prefix> \
  cargo test --locked -p polis-topic-probe-runner --test container -- --ignored --test-threads 4
```

`make check-topic-comparison` makes that image itself (with the contract
line beside the stand-ins as `contract-line.json`, for `request-line.sh`,
which the end-to-end tests in `../polis-topic-probe-reader/tests/end_to_end.rs`
start), runs these tests and those, and removes the image afterwards.

A program that prints the contract line (relayed byte for byte), one that
stalls (`time_limit`; the name is gone afterwards), one that fills memory
(`memory_limit`), one that prints megabytes (`output_over_bound`), one that
floods standard error (counted, bounded, never copied), one that tries the
network, a write to the root and to the mount, a write past the scratch, a
read outside the mount, root, capabilities, privilege gain, the environment
and the runtime's socket, each of which fails inside (the line is relayed);
a duplicate key, `equal` beside one `measured` stage, another attempt's
identity, a failing exit; a runtime that refuses a setting, one that drops
one quietly and one that warns it dropped one (`isolation_unavailable`; the
program never starts); database connection strings in the runner's
environment, which the runtime's command line never sees; an image not on
the host (`image_unavailable`).
