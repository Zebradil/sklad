# syntax=docker/dockerfile:1.27@sha256:bde3983e9c939224420ddaf6b784cc30e09b035a4dea01f581230c50809f372e

# Two-stage build. The builder compiles the workspace with BuildKit cache
# mounts for cargo's registry, git, and target dirs, so dependencies are not
# recompiled across CI runs (the mounts are persisted by buildkit-cache-dance
# in the workflow). Runtime is debian-slim (not distroless) because the
# auto_push pipeline shells out to `git push` over SSH and the healthcheck
# shells out to `wget`; both need real binaries in the image.
ARG RUST_VERSION=1.98

FROM rust:${RUST_VERSION}-slim-bookworm AS builder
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
WORKDIR /app
COPY . .
# Cache mounts keep cargo's registry/git and the target dir warm between
# builds; only changed workspace crates recompile. The compiled artifacts
# live inside the target mount and do NOT persist into the image layer, so
# copy the two binaries out to /out, which COPY --from=builder can read.
# CARGO_HOME is /usr/local/cargo in the official rust image.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/app/target,sharing=locked \
    cargo build --release -p kbmcp-server \
    && mkdir -p /out \
    && cp target/release/kbmcp-server target/release/kb-mcp /out/

FROM debian:bookworm-slim@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251 AS runtime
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
COPY --from=builder /out/kbmcp-server /usr/local/bin/kbmcp-server
COPY --from=builder /out/kb-mcp /usr/local/bin/kb-mcp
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
