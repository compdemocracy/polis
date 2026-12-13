# syntax=docker/dockerfile:1.4
FROM rust:1.98.1-bookworm AS migrate-build
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates=20250419~deb12u2 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY queue-rs/ .
RUN --mount=type=cache,target=/usr/local/cargo/registry,id=server-char-cargo-registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,id=server-char-cargo-git,sharing=locked \
    --mount=type=cache,target=/src/target,id=server-char-target,sharing=locked \
    cargo build --locked --release -p polis-migrate \
 && cp /src/target/release/polis-migrate /polis-migrate

FROM node:22.23.4-bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends libssl3 ca-certificates=20250419~deb12u2 && rm -rf /var/lib/apt/lists/*
COPY --from=migrate-build /polis-migrate /usr/local/bin/polis-migrate
ENV POLIS_MIGRATE_BIN=/usr/local/bin/polis-migrate
