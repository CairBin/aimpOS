# syntax=docker/dockerfile:1
# Multi-stage release build for AIMP (All In My Power) — Kernel & Compute Node

FROM rust:1.85-bookworm AS builder
WORKDIR /src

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
EXPOSE 7070

ENTRYPOINT ["aimp"]
CMD ["--help"]
