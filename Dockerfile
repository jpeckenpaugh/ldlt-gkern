# syntax=docker/dockerfile:1

# Reproducible test image for ldlt-gkern.
#
# Pinned base tag. Bump deliberately and re-run `docker build`; the image is
# intended for local/CI validation of the full parent-repo test suite.
FROM ubuntu:24.04

ARG DEBIAN_FRONTEND=noninteractive
ARG UV_VERSION=0.13.1
ARG NODE_VERSION=26.12.0
ARG RUST_VERSION=1.99.1
ARG PYTHON_VERSION=3.13

ENV DEBIAN_FRONTEND=${DEBIAN_FRONTEND} \
    LANG=C.UTF-8 \
    LC_ALL=C.UTF-8 \
    PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1 \
    UV_VERSION=${UV_VERSION} \
    UV_PYTHON_INSTALL_DIR=/opt/uv/python \
    UV_PYTHON=${PYTHON_VERSION} \
    UV_LINK_MODE=copy \
    UV_CACHE_DIR=/home/app/.cache/uv \
    CARGO_NET_RETRY=5 \
    CARGO_HTTP_TIMEOUT=120 \
    PATH=/home/app/.local/bin:/home/app/.cargo/bin:/usr/local/cargo/bin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

# System packages needed by Python/SQLite, Rust native builds (wasmtime, libsqlite3),
# Node sidecars/runners, and git-based component provenance checks.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential \
        ca-certificates \
        curl \
        git \
        libsqlite3-dev \
        pkg-config \
        python3 \
        sqlite3 \
        xz-utils \
    && rm -rf /var/lib/apt/lists/*

# Node.js 26.12 from the official binary distribution (supports amd64/arm64 builders).
RUN set -eux; \
    case "$(dpkg --print-architecture)" in \
        amd64) node_arch=x64 ;; \
        arm64) node_arch=arm64 ;; \
        *) echo "unsupported architecture: $(dpkg --print-architecture)" >&2; exit 1 ;; \
    esac; \
    curl -fsSL "https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-${node_arch}.tar.xz" -o /tmp/node.tar.xz; \
    tar -xJf /tmp/node.tar.xz -C /usr/local --strip-components=1 --no-same-owner; \
    rm -f /tmp/node.tar.xz; \
    node --version

# uv pinned, plus a uv-managed CPython 3.13 shared read-only with the runtime user.
RUN set -eux; \
    curl -LsSf "https://astral.sh/uv/${UV_VERSION}/install.sh" | env UV_INSTALL_DIR=/usr/local/bin sh; \
    uv --version; \
    uv python install "${PYTHON_VERSION}"; \
    chmod -R a+rX /opt/uv

RUN useradd --create-home --uid 10001 --shell /bin/bash app \
    && mkdir -p /app /home/app/.cache/uv /home/app/.cargo /home/app/.rustup \
    && chown -R app:app /home/app /app

USER app
WORKDIR /app

ENV HOME=/home/app \
    RUSTUP_HOME=/home/app/.rustup \
    CARGO_HOME=/home/app/.cargo \
    UV_PYTHON_DOWNLOADS=never

# Rust 1.99.1 with fmt/clippy and the wasm32 target required by Phase 1.
RUN set -eux; \
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
        | sh -s -- -y --no-modify-path --profile minimal --default-toolchain "${RUST_VERSION}"; \
    rustup component add rustfmt clippy; \
    rustup target add wasm32-unknown-unknown; \
    rustc --version; \
    cargo --version; \
    node --version; \
    uv --version

# The build context must contain the populated grounded-kernel submodule working
# tree (and its submodule gitdir, retained via .dockerignore) plus all phases.
COPY --chown=app:app . /app

RUN set -eux; \
    test -f grounded-kernel/pyproject.toml; \
    test -f grounded-kernel/src/grounded_kernel/__init__.py; \
    test -f grounded-kernel/uv.lock; \
    test -f phase1/host-rs/Cargo.lock; \
    test -f phase2/core-rs/Cargo.lock; \
    test -f phase3/host-rs/Cargo.lock; \
    git -C grounded-kernel rev-parse --verify HEAD; \
    test -z "$(git -C grounded-kernel status --porcelain)"

# Create both project environments (root harness and grounded-kernel oracle).
RUN set -eux; \
    uv sync --locked; \
    uv sync --project grounded-kernel --locked

# Pre-fetch every Cargo registry dependency so component scripts using
# `cargo --offline` work inside the container.
RUN set -eux; \
    for dir in phase1/host-rs phase2/core-rs phase3/host-rs; do \
        echo "Fetching Cargo dependencies for ${dir}"; \
        (cd "${dir}" && cargo fetch --locked); \
    done

# Full test suite is the default command. It is intentionally not run at image
# build time because it compiles wasmtime/Phase 1-3 Rust crates and runs the
# multi-language conformance suites; run `docker run --rm <image>` or the
# scripts/ci/container-smoke.sh --full helper to exercise it.
CMD ["uv","run","pytest","-v"]
