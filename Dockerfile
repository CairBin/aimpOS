# syntax=docker/dockerfile:1
# Multi-stage release build for AIMP (All In My Power) — Kernel & Compute Node
# Supports both linux/amd64 and linux/arm64 (e.g., Raspberry Pi 4/5 64-bit OS).
# Tune parallelism on low-RAM boards: --build-arg CARGO_BUILD_JOBS=2

FROM rust:1-bookworm AS builder
WORKDIR /src

# Default to 2 parallel cargo jobs to avoid OOM on 2GB/4GB Raspberry Pi boards;
# override with --build-arg CARGO_BUILD_JOBS=8 on high-core x86_64 servers.
ARG CARGO_BUILD_JOBS=2
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}

# Cache dependency compilation
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --release -p aimp-cli --locked

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    git \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /src/target/release/aimp /usr/local/bin/aimp

# Default working directory for state DB, config, and temporary worktrees
WORKDIR /data
EXPOSE 7070 7071

ENTRYPOINT ["aimp"]
CMD ["--help"]
