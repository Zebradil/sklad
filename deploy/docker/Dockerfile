# syntax=docker/dockerfile:1.7

# Multi-stage build using cargo-chef for cacheable dependency compilation.
# Stages: chef (toolchain) → planner (recipe) → builder (cook + build) → runtime.
# Runtime is debian-slim (not distroless) because the auto_push pipeline
# shells out to `git push` over SSH and the healthcheck shells out to
# `wget`; both need real binaries in the image.
ARG RUST_VERSION=1.90

FROM rust:${RUST_VERSION}-slim-bookworm AS chef
# git2 uses vendored-openssl, so OpenSSL is built from source: needs full
# perl (FindBin.pm), make, and a C toolchain. pkg-config/libssl-dev are
# kept for any crate that links system OpenSSL.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        pkg-config \
        libssl-dev \
        perl \
        make \
        gcc \
        g++ \
    && rm -rf /var/lib/apt/lists/*
RUN cargo install cargo-chef --locked --version 0.1.71
WORKDIR /app

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json
COPY . .
RUN cargo build --release -p kbmcp-server

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        git \
        openssh-client \
        wget \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 65532 nonroot \
    && useradd --system --uid 65532 --gid 65532 --home /home/nonroot --create-home nonroot
# Two binaries from the kbmcp-server package: the server (kbmcp-server) and
# the CLI (kb-mcp, which owns `init`/`token`). Ship both under their real
# names — the init container shells out to `kb-mcp init` to bootstrap the KB.
COPY --from=builder /app/target/release/kbmcp-server /usr/local/bin/kbmcp-server
COPY --from=builder /app/target/release/kb-mcp /usr/local/bin/kb-mcp
# The KB lives on a mounted volume whose dir is typically root-owned, while
# the process runs as nonroot. libgit2 (like git) refuses such "dubious
# ownership" repos. Allowlist all paths system-wide so it opens regardless
# of volume owner; the container is single-purpose and single-user.
RUN git config --system --add safe.directory '*'
EXPOSE 8080
# Pin HOME so git/ssh write any incidental files (e.g. `~/.ssh/` perms
# probes, transient lockfiles) under nonroot's home instead of falling
# back to `/` and tripping read-only-FS errors at runtime.
ENV HOME=/home/nonroot
USER nonroot:nonroot
ENTRYPOINT ["/usr/local/bin/kbmcp-server"]
