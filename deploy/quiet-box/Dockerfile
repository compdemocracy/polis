ARG RUST_VERSION
FROM rust:${RUST_VERSION}-bookworm AS build
ARG SERIES
ARG COMMIT
COPY source.tar /tmp/source.tar
WORKDIR /src
RUN tar -xf /tmp/source.tar && test "$(git get-tar-commit-id < /tmp/source.tar)" = "$COMMIT"
WORKDIR /src/queue-rs
ENV CARGO_TARGET_DIR=/root/polis-work/cargo-target-timing
RUN set -eu; case "$SERIES" in \
      vote-safety) set -- -p polis-api --features db-tests --bin polis-api ;; \
      math-load) set -- --release -p polis-queue-adapter --features jobs-integration --test math_participation_load ;; \
      *) exit 2 ;; esac; \
    cargo test --locked --no-run --message-format=json-render-diagnostics "$@" > /tmp/build.json && \
    python3 -c 'import json,shutil; rows=map(json.loads,open("/tmp/build.json")); [exe]=[r["executable"] for r in rows if r.get("executable") and r["profile"]["test"]]; shutil.copy2(exe,"/timing-test")'
RUN mkdir /export && if [ "$SERIES" = math-load ]; then \
      pin=$(sed -n 's/^const OPEN_DATA_COMMIT: \&str = "\([0-9a-f]\{40\}\)";/\1/p' tests/math_participation_load.rs); \
      test -n "$pin" && for file in votes.csv comments.csv; do \
        curl --fail --silent --show-error --location --retry 3 "https://raw.githubusercontent.com/compdemocracy/openData/$pin/bg2050-volunteers/$file" -o "/export/$file" || exit 1; \
      done; fi

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends libssl3 ca-certificates && rm -rf /var/lib/apt/lists/*
ARG SERIES
ARG COMMIT
LABEL org.opencontainers.image.revision="$COMMIT" org.pol.is.timing-series="$SERIES"
COPY --from=build /timing-test /usr/local/bin/timing-test
COPY --from=build /export /export
COPY --from=build /src /src
WORKDIR /src/queue-rs
ENTRYPOINT ["/usr/local/bin/timing-test"]
