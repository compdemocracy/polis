# syntax=docker/dockerfile:1.4
# ---- Stage 0: polis-jobs, the queue worker daemon (queue-rs) ----
# Built from the named build context `queue-rs` (the repository's queue-rs/
# directory): compose passes it as additional_contexts; a plain build passes
#   docker build --build-context queue-rs=queue-rs delphi
# Built on Debian 12 so the binary also runs on an older cached
# python:3.12-slim (Debian 12); glibc is forward compatible to Debian 13.
# The toolchain matches queue-rs/rust-toolchain.toml (1.98.1).
FROM docker.io/library/rust:1.98.1-slim-bookworm AS polis-jobs
RUN apt-get update \
 && apt-get install -y --no-install-recommends pkg-config libssl-dev ca-certificates=20250419~deb12u2 \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY --from=queue-rs . .
# polis-topic-map, the topic map's generator, is built beside them: a run
# whose daemon sets DELPHI_TOPIC_MAP_DOCUMENT=1 calls it to store its map
# (polismath/delphi_storage/topic_map.py); `polis-topic-map from-run` makes
# the map of a run stored before that. polis-topic-names, the topic namer,
# is built beside them too: a run given --namer calls it to name its topics
# (umap_narrative/topic_namer.py). polis-routing-jobs, the comment scores
# worker (docker-compose.yml: scores-worker), is built by a command of its own:
# in one command cargo gives a shared dependency every package's features, and
# polis-math-routing's would change how the other four are compiled.
RUN --mount=type=cache,target=/usr/local/cargo/registry,id=delphi-polis-jobs-cargo-registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,id=delphi-polis-jobs-cargo-git,sharing=locked \
    --mount=type=cache,target=/src/target,id=delphi-polis-jobs-target,sharing=locked \
    cargo build --release --locked -p polis-queue-adapter -p polis-topic-map -p polis-topic-names \
      --bin polis-jobs --bin polis-delphi-shadow --bin polis-topic-map --bin polis-topic-names \
 && cp target/release/polis-jobs /polis-jobs \
 && cp target/release/polis-delphi-shadow /polis-delphi-shadow \
 && cp target/release/polis-topic-map /polis-topic-map \
 && cp target/release/polis-topic-names /polis-topic-names \
 && test -x /polis-topic-names \
 && /polis-jobs --version && /polis-delphi-shadow --version \
 && /polis-topic-map 2>&1 | grep -q "polis-topic-map store" \
 && /polis-topic-map 2>&1 | grep -q "polis-topic-map derived-worker" \
 && /polis-topic-map 2>&1 | grep -q "polis-topic-map shadow-scheduler" \
 && cargo build --release --locked -p polis-math-routing --bin polis-routing-jobs \
 && cp target/release/polis-routing-jobs /polis-routing-jobs \
 && /polis-routing-jobs --version

# Explicit reference binary; never copied into the final image.
FROM polis-jobs AS polis-jobs-test
RUN --mount=type=cache,target=/usr/local/cargo/registry,id=delphi-polis-jobs-test-cargo-registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,id=delphi-polis-jobs-test-cargo-git,sharing=locked \
    --mount=type=cache,target=/src/target,id=delphi-polis-jobs-test-target,sharing=locked \
    cargo build --release --locked --features graph-test-models --bin polis-jobs --bin polis-delphi-shadow \
 && cp target/release/polis-jobs /polis-jobs-test \
 && cp target/release/polis-delphi-shadow /polis-delphi-shadow-test

# ---- Stage 1: Builder ----
  FROM python:3.12-slim-trixie AS trust
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates=20250419+deb13u1 \
 && rm -rf /var/lib/apt/lists/*

# ---- The embedding model (granite-embedding-311m-multilingual-r2), fetched once, at build time ----
# The files and the revision are pinned in embedding-model.lock.json; the fetch
# refuses any file whose SHA-256 differs from the lock, so every image built
# from this file carries the same bytes. The UMAP stage reads this directory
# when DELPHI_EMBED_MODEL_PATH names it (docker-compose.yml's delphi and
# delphi-shadow services do), and checks the files against
# DELPHI_EMBED_MODEL_LOCK first; unset, the default model is fetched by name
# once, at the lock's revision, and checked against the same lock. About 627 MB.
FROM trust AS embedding-model
RUN pip install --no-cache-dir huggingface-hub==0.36.0
COPY embedding-model.lock.json /opt/polis/embedding/granite-embedding-311m-multilingual-r2.lock.json
COPY polismath/embedding_model.py polismath/job-models.json /tmp/
RUN python /tmp/embedding_model.py fetch \
      --lock /opt/polis/embedding/granite-embedding-311m-multilingual-r2.lock.json \
      --dest /opt/polis/embedding/granite-embedding-311m-multilingual-r2 \
 && rm /tmp/embedding_model.py

  FROM trust AS builder

  # Define a build argument to signal if we should install CPU-specific torch
  ARG USE_CPU_TORCH=false
  ARG AWS_REGION

  ENV PYTHONDONTWRITEBYTECODE=1
  ENV PYTHONUNBUFFERED=1
  ENV UV_SYSTEM_PYTHON=1

  # Install uv for faster package installation (~2x faster than pip)
  # Placed in /opt/uv (not /usr/local/bin) to avoid leaking into the final/prod image
  # via the blanket COPY --from=builder /usr/local/bin in Stage 2.
  COPY --from=ghcr.io/astral-sh/uv:0.13.4@sha256:9f130421e930bfbdc563c00740466603f8723158e90297d07957c2294640262b /uv /opt/uv/uv
  ENV PATH="/opt/uv:$PATH"

  RUN apt-get update && \
      apt-get install -y --no-install-recommends \
          git \
          build-essential \
          cmake \
          gcc \
          g++ \
          gfortran \
          libopenblas-dev \
          curl \
      && apt-get clean && \
      rm -rf /var/lib/apt/lists/*

  WORKDIR /app

  # ===== OPTIMIZATION: Install dependencies FIRST (cached layer) =====
  # Copy only dependency files first - this layer is cached unless dependencies change
  COPY pyproject.toml requirements.lock ./

# Install dependencies from lock file (cached layer - reused unless requirements.lock changes)
# BuildKit cache mount keeps uv cache between builds for faster rebuilds
# If USE_CPU_TORCH is true, we install CPU-specific wheels and filter them out of the lockfile
RUN --mount=type=cache,target=/root/.cache/uv \
    if [ "$USE_CPU_TORCH" = "true" ]; then \
        echo "USE_CPU_TORCH=true: Installing CPU-only PyTorch..." && \
        uv pip install --index-url https://download.pytorch.org/whl/cpu \
            torch==2.8.0 \
            torchvision==0.23.0 \
            torchaudio==2.8.0 && \
        echo "Filtering standard torch packages from requirements.lock..." && \
        grep -vE "^(torch|torchvision|torchaudio)==" requirements.lock > requirements.filtered.lock && \
        uv pip install -r requirements.filtered.lock; \
    else \
        echo "USE_CPU_TORCH=false: Installing standard dependencies..." && \
        uv pip install -r requirements.lock; \
    fi

  # ===== OPTIMIZATION: Copy source code LAST (busts cache on code changes) =====
  # Copy source code - this layer rebuilds when code changes but reuses dependency layers above
  COPY polismath/ ./polismath/
  COPY umap_narrative/ ./umap_narrative/
  COPY scripts/ ./scripts/
  COPY *.py ./

  # Install the project package (without dependencies - they're already installed)
  # This registers entry points and installs the package in development mode
  RUN --mount=type=cache,target=/root/.cache/uv \
      uv pip install --no-deps .

  RUN echo "--- PyTorch Check (after pyproject.toml installation) ---" && \
      pip show torch torchvision torchaudio && \
      python -c "import torch; print(f'Torch version: {torch.__version__}'); print(f'CUDA available: {torch.cuda.is_available()}')" && \
      echo "--- Looking for NVIDIA/CUDA libs ---" && \
      (ls -lhR /usr/local/lib/python3.12/site-packages/nvidia || echo "NVIDIA directory not found.") && \
      (ls -lhR /usr/local/lib/python3.12/site-packages/torch/lib/*cuda* || echo "No CUDA libs in torch/lib.")

# ---- Stage 2a: Runtime base (OS packages + RDS CA; independent of app & Rust edits) ----
FROM trust AS runtime-deps

ENV PYTHONDONTWRITEBYTECODE=1
ENV PYTHONUNBUFFERED=1
ENV AWS_REGION=${AWS_REGION:-us-east-1}

RUN apt-get update && \
    apt-get install -y --no-install-recommends \
        curl \
    && apt-get clean && \
    rm -rf /var/lib/apt/lists/*

# The job daemon verifies the Postgres server with this pinned public RDS CA
# (POLIS_JOBS_CA_FILE), the same bundle and checksum as the server image.
RUN mkdir -p /etc/polis \
 && curl --fail --location --proto '=https' --tlsv1.2 -o /etc/polis/rds-ca.pem https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem \
 && echo '90a6f1a7978a1b1b096dca6c57511ca48d3b8cf052f8e704baf358f34ea2f21b  /etc/polis/rds-ca.pem' | sha256sum -c -

WORKDIR /app

# ---- Stage 2b: Final ----
FROM runtime-deps AS final

# The embedding model's pinned files and their lock (read when
# DELPHI_EMBED_MODEL_PATH names them; the lock is also the one a by-name load of
# the default model is checked against; see the embedding-model stage).
COPY --from=embedding-model /opt/polis/embedding /opt/polis/embedding

# Copy installed packages from builder stage
COPY --from=builder /usr/local/lib/python3.12/site-packages /usr/local/lib/python3.12/site-packages
COPY --from=builder /usr/local/bin /usr/local/bin

# Copy source code from builder stage (already built into the package)
COPY --from=builder /app/polismath/ ./polismath/
COPY --from=builder /app/scripts/ ./scripts/
COPY --from=builder /app/umap_narrative/ ./umap_narrative/
COPY --from=builder /app/*.py ./

RUN mkdir -p data
EXPOSE 8080
# PYTHONPATH not needed since packages are properly installed via pip

# Make scripts executable
RUN chmod +x run_delphi.py scripts/setup_ollama.sh

# The un-flip rehearsal's one-shot rebuild of listed conversations under a
# non-served label (P-078 PR-H): polismath/tools/engine_rebuild.py.
RUN install -d /opt/polis-unflip && \
    install -m 0755 scripts/engine-rebuild /opt/polis-unflip/engine-rebuild

# The queue worker daemon. polis-jobs.service on a worker box runs this image
# with the command `polis-jobs` (cdk/launchTemplates.ts); every other service
# keeps the CMD below and never starts it. It exits 0 at once unless
# POLIS_JOBS_ENABLED=1.
COPY --from=polis-jobs /polis-jobs /usr/local/bin/polis-jobs
# The Delphi shadow's scheduler (queue-rs/src/shadow). Nothing starts it but
# the profile-enabled delphi-shadow-scheduler service; it exits 0 at once unless
# DELPHI_SHADOW_ENABLED=1.
COPY --from=polis-jobs /polis-delphi-shadow /usr/local/bin/polis-delphi-shadow
# The topic map's generator. Nothing runs it unless a run's daemon sets
# DELPHI_TOPIC_MAP_DOCUMENT=1.
COPY --from=polis-jobs /polis-topic-map /usr/local/bin/polis-topic-map
# The topic namer. Nothing runs it unless a run is given --namer, and no
# admission gives one yet.
COPY --from=polis-jobs /polis-topic-names /usr/local/bin/polis-topic-names
# The comment scores worker. Nothing starts it but the profile-enabled
# scores-worker service; it exits 0 at once unless POLIS_JOBS_ROUTING_WORKER=1.
COPY --from=polis-jobs /polis-routing-jobs /usr/local/bin/polis-routing-jobs

# The Datadog tracer (the ddtrace package stays installed) wraps the job poller
# only when DD_TRACE_ENABLED=true. With no Datadog agent listening, ddtrace-run
# logs a failed-send error and traceback for every flush, which buried the
# poller's own output; tracing is therefore off unless explicitly enabled.
CMD ["bash", "-c", "\
  if [ \"${DELPHI_RESULT_BACKEND}\" = \"postgres\" ]; then export POLIS_JOBS_ENABLED=1; exec polis-jobs; fi; \
  echo 'Ensuring DynamoDB tables are set up (runs in all environments)...'; \
  python create_dynamodb_tables.py --region ${AWS_REGION} && \
  echo 'DynamoDB table setup script finished.'; \
  \
  if [ -n \"${DYNAMODB_ENDPOINT}\" ]; then \
    echo 'DYNAMODB_ENDPOINT is set, assuming local/dev environment. Running additional local setup scripts...'; \
    echo 'Setting up MinIO bucket...' && python setup_minio.py && \
    echo 'Setting up Ollama model (local script)...' && ./scripts/setup_ollama.sh || echo 'Ollama setup failed or skipped — continuing to start job poller...'; \
    echo 'Starting job poller without ddtrace...' && \
    python scripts/job_poller.py --interval=2; \
  else \
    echo 'DYNAMODB_ENDPOINT is not set, assuming production-like environment. Skipping local setup scripts.'; \
    if [ \"${DD_TRACE_ENABLED}\" = \"true\" ]; then \
      echo 'DD_TRACE_ENABLED=true: starting job poller WITH ddtrace...' && \
      ddtrace-run python scripts/job_poller.py --interval=2 --region ${AWS_REGION}; \
    else \
      echo 'Starting job poller WITHOUT ddtrace (set DD_TRACE_ENABLED=true to trace)...' && \
      python scripts/job_poller.py --interval=2 --region ${AWS_REGION}; \
    fi; \
  fi \
"]

# ---- Stage 3a: Test build tools (immune to both queue-rs/ and delphi/ source edits) ----
FROM runtime-deps AS test-tools

# Install build tools needed for dev dependencies (e.g., line-profiler), and
# jq: the deploy-hook tests run the hook's jq programs with the real jq.
RUN apt-get update && \
    apt-get install -y --no-install-recommends \
        build-essential \
        gcc \
        g++ \
        jq \
    && apt-get clean && \
    rm -rf /var/lib/apt/lists/*

# Copy uv from official image so builder source edits do not invalidate this layer
COPY --from=ghcr.io/astral-sh/uv:0.13.4@sha256:9f130421e930bfbdc563c00740466603f8723158e90297d07957c2294640262b /uv /usr/local/bin/uv
ENV UV_SYSTEM_PYTHON=1

# ---- Stage 3b: Test ----
FROM test-tools AS test
COPY --from=embedding-model /opt/polis/embedding /opt/polis/embedding
COPY --from=builder /usr/local/lib/python3.12/site-packages /usr/local/lib/python3.12/site-packages
COPY --from=builder /usr/local/bin /usr/local/bin
COPY --from=builder /app/polismath/ ./polismath/
COPY --from=builder /app/scripts/ ./scripts/
COPY --from=builder /app/umap_narrative/ ./umap_narrative/
COPY --from=builder /app/*.py ./
RUN mkdir -p data && chmod +x run_delphi.py scripts/setup_ollama.sh && \
    install -d /opt/polis-unflip && \
    install -m 0755 scripts/engine-rebuild /opt/polis-unflip/engine-rebuild
EXPOSE 8080

COPY pyproject.toml .

# Install dev dependencies (pytest, etc.) using caching; never invalidated by queue-rs/ edits.
RUN --mount=type=cache,target=/root/.cache/uv \
    uv pip install ".[dev]"

COPY --from=polis-jobs /polis-topic-map /usr/local/bin/polis-topic-map
COPY --from=polis-jobs /polis-topic-names /usr/local/bin/polis-topic-names
COPY --from=polis-jobs /polis-routing-jobs /usr/local/bin/polis-routing-jobs
COPY --from=polis-jobs-test /polis-jobs-test /usr/local/bin/polis-jobs
COPY --from=polis-jobs-test /polis-delphi-shadow-test /usr/local/bin/polis-delphi-shadow
COPY tests/job_graph/graph_test_models.py tests/job_graph/job-test-models.json /app/scripts/

# Default command for test container (can be overridden)
CMD ["tail", "-f", "/dev/null"]
