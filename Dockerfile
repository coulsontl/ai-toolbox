# syntax=docker/dockerfile:1
# AI Toolbox headless Docker image (multi-arch: linux/amd64 + linux/arm64).
#
# Stages:
#   web-builder   Builds the browser/panel frontend (dist-web) with Node + pnpm.
#   rust-builder  Cross-compiles ai-toolbox-server and the aitoolbox CLI on the
#                 build host architecture without QEMU (amd64 -> arm64 uses the
#                 aarch64 GNU C toolchain).
#   bun-fetcher   Downloads the pinned Bun release and verifies its SHA-256.
#   node-runtime  Target-arch Node.js 24 (Trixie) binaries for MCP servers and
#                 community plugins.
#   uv-runtime    Target-arch uv/uvx binaries for Python tooling.
#   runtime       debian:13-slim, non-root uid/gid 65532, tini as PID 1, with
#                 bundled Bun, Python 3 (+ venv), Node.js/npm/npx and uv/uvx.
#
# Optional build args:
#   HTTP_PROXY / HTTPS_PROXY   Build-time network proxy (empty by default).
#   BUN_VERSION                Override the pinned Bun version (must match
#                              tauri/src/plugins/bun_runtime.rs).
#   BUN_DOWNLOAD_BASE          Mirror base replacing
#                              https://github.com/oven-sh/bun/releases/download

# ── Stage 1: panel frontend ────────────────────────────────────────────────
FROM --platform=$BUILDPLATFORM node:22-bookworm-slim AS web-builder
WORKDIR /build

ARG HTTP_PROXY=""
ARG HTTPS_PROXY=""

# Corepack picks the pnpm version from package.json#packageManager. HUSKY=0
# skips the repository-only prepare hook because .git is not in the context.
ENV COREPACK_ENABLE_DOWNLOAD_PROMPT=0 \
    HUSKY=0
RUN corepack enable

# Install dependencies in their own layer so source edits do not reinstall.
COPY package.json pnpm-lock.yaml ./
RUN pnpm install --frozen-lockfile

COPY tsconfig.json tsconfig.node.json vite.config.ts index.html ./
COPY public ./public
COPY scripts/build-web.mjs ./scripts/build-web.mjs
COPY web ./web
COPY tauri/icons/tray/macos/statusbar_template@3x.png ./tauri/icons/tray/macos/statusbar_template@3x.png
# public/tray-icon.png is a git symlink to the icon above. It dangles inside the
# Linux container and a Windows checkout materializes it as a text placeholder,
# so replace it with a real PNG copy before building.
# web/test is not part of the image and references files outside this context;
# remove it so tsc --noEmit succeeds even if .dockerignore is bypassed.
RUN rm -rf web/test \
    && rm -f public/tray-icon.png \
    && cp tauri/icons/tray/macos/statusbar_template@3x.png public/tray-icon.png \
    && node ./scripts/build-web.mjs --out-dir dist-web

# ── Stage 2: Rust binaries (headless server + CLI) ─────────────────────────
# The runtime image is debian:13-slim (glibc 2.41). Building with bookworm
# (glibc 2.36) keeps the binaries forward-compatible: glibc only guarantees
# that newer runtimes run older binaries, never the reverse.
FROM --platform=$BUILDPLATFORM rust:1-bookworm AS rust-builder
WORKDIR /build

# TARGETARCH / BUILDARCH are BuildKit predefined args; redeclare them in the
# stage or they are empty inside RUN. Only supported combinations are kept.
ARG TARGETARCH
ARG BUILDARCH
ARG HTTP_PROXY=""
ARG HTTPS_PROXY=""

RUN case "$BUILDARCH/$TARGETARCH" in \
        amd64/amd64|amd64/arm64|arm64/arm64) ;; \
        *) echo "rust-builder: unsupported platform combination $BUILDARCH -> $TARGETARCH (expected amd64/amd64, amd64/arm64 or arm64/arm64)" >&2; exit 1 ;; \
    esac

# Cross-compiling for arm64 uses the native x86_64 compiler for host build
# scripts plus the aarch64 C toolchain for C sources (rusqlite bundled SQLite,
# ring, jemalloc, rquickjs). libc6-dev-arm64-cross is only a Recommends of
# gcc-aarch64-linux-gnu, so list it explicitly under --no-install-recommends.
RUN if [ "$TARGETARCH" = "arm64" ] && [ "$BUILDARCH" = "amd64" ]; then \
        rustup target add aarch64-unknown-linux-gnu \
        && apt-get update \
        && apt-get install -y --no-install-recommends gcc-aarch64-linux-gnu g++-aarch64-linux-gnu libc6-dev-arm64-cross \
        && rm -rf /var/lib/apt/lists/*; \
    fi

ENV CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    CXX_aarch64_unknown_linux_gnu=aarch64-linux-gnu-g++

# Unified build script: native build for amd64/amd64 and arm64/arm64, cross
# build with --target aarch64-unknown-linux-gnu for amd64 -> arm64. The two
# crates use separate target directories (cli/ is a standalone crate with its
# own lockfile).
RUN printf '%s\n' \
    '#!/bin/sh' \
    'set -eu' \
    'target_args=""' \
    'if [ "$TARGETARCH" = "arm64" ] && [ "$BUILDARCH" = "amd64" ]; then' \
    '  target_args="--target aarch64-unknown-linux-gnu"' \
    'fi' \
    'cd /build/tauri' \
    'cargo build --locked --release -p ai-toolbox-server $target_args --target-dir /build/target' \
    'cd /build/cli' \
    'cargo build --locked --release $target_args --target-dir /build/target-cli' \
    > /build/cargo-build.sh \
    && chmod +x /build/cargo-build.sh

COPY tauri/Cargo.toml tauri/Cargo.lock tauri/
COPY tauri/crates/rpc-macros/Cargo.toml tauri/crates/rpc-macros/
COPY tauri/crates/server/Cargo.toml tauri/crates/server/
COPY cli/Cargo.toml cli/Cargo.lock cli/

# Stub sources compile the whole dependency tree once; this layer becomes the
# cache base for subsequent source-only changes.
RUN mkdir -p tauri/src tauri/crates/rpc-macros/src tauri/crates/server/src cli/src \
    && printf 'pub fn _stub() {}\n' > tauri/src/lib.rs \
    && printf 'fn main() {}\n' > tauri/src/main.rs \
    && : > tauri/crates/rpc-macros/src/lib.rs \
    && printf 'fn main() {}\n' > tauri/crates/server/src/main.rs \
    && : > tauri/crates/server/src/lib.rs \
    && printf 'fn main() {}\n' > tauri/build.rs \
    && printf 'fn main() {}\n' > cli/src/main.rs
RUN /build/cargo-build.sh

# Real sources plus every compile-time include_str! / include_bytes! input:
# - tauri/src/**            Rust sources, including local JS page/host assets
# - tauri/build.rs          No-op build script in headless mode
# - tauri/resources/**      Embedded JSON catalogs and the built-in ai-toolbox Skill
# - tauri/tauri.conf.json   Included by app_paths tests (copied for completeness)
# - tauri/icons/**          Desktop-only tray include_bytes! (not built here)
# COPY preserves source mtimes older than the stub artifacts, so touch the
# real sources before rebuilding; otherwise cargo can skip the recompilation.
COPY tauri/src/ tauri/src/
COPY tauri/crates/rpc-macros/src/ tauri/crates/rpc-macros/src/
COPY tauri/crates/server/src/ tauri/crates/server/src/
COPY tauri/build.rs tauri/
COPY tauri/resources/ tauri/resources/
COPY tauri/tauri.conf.json tauri/
COPY tauri/icons/ tauri/icons/
COPY cli/src/ cli/src/
RUN find tauri/src tauri/crates/rpc-macros/src tauri/crates/server/src -type f -exec touch {} + \
    && touch tauri/build.rs \
    && find cli/src -type f -exec touch {} + \
    && /build/cargo-build.sh \
    && mkdir -p /build/out \
    && if [ "$TARGETARCH" = "arm64" ] && [ "$BUILDARCH" = "amd64" ]; then \
         cp /build/target/aarch64-unknown-linux-gnu/release/ai-toolbox-server /build/out/ai-toolbox-server; \
         cp /build/target-cli/aarch64-unknown-linux-gnu/release/aitoolbox /build/out/aitoolbox; \
       else \
         cp /build/target/release/ai-toolbox-server /build/out/ai-toolbox-server; \
         cp /build/target-cli/release/aitoolbox /build/out/aitoolbox; \
       fi

# ── Stage 3: pinned Bun runtime ────────────────────────────────────────────
# Assets and SHA-256 values must match tauri/src/plugins/bun_runtime.rs so the
# plugin host accepts the preinstalled Bun as a system runtime (>= BUN_VERSION)
# and never needs to download it at runtime.
FROM --platform=$BUILDPLATFORM debian:13-slim AS bun-fetcher

ARG TARGETARCH
ARG BUN_VERSION=1.4.2
ARG BUN_DOWNLOAD_BASE=https://github.com/oven-sh/bun/releases/download
ARG HTTP_PROXY=""
ARG HTTPS_PROXY=""

RUN set -eu; \
    case "$TARGETARCH" in \
        amd64) \
            bun_asset="bun-linux-x64-baseline.zip"; \
            bun_sha256="c678040f14fe0440eb839d37cbd0ce4c051a32da72806ac97de6a6aab6bf728f"; \
            ;; \
        arm64) \
            bun_asset="bun-linux-aarch64.zip"; \
            bun_sha256="54328bbc2d9c8e0c9f892c544d66c57a83b84139e34909e5ee81758f1ac8fda7"; \
            ;; \
        *) echo "bun-fetcher: unsupported TARGETARCH '$TARGETARCH'" >&2; exit 1 ;; \
    esac; \
    apt-get update \
        && apt-get install -y --no-install-recommends ca-certificates curl unzip \
        && rm -rf /var/lib/apt/lists/*; \
    mkdir -p /out /tmp/bun; \
    download_base="${BUN_DOWNLOAD_BASE%/}"; \
    url="${download_base}/bun-v${BUN_VERSION}/${bun_asset}"; \
    echo "Downloading pinned Bun ${BUN_VERSION} (${bun_asset})"; \
    curl -fsSL --retry 5 --retry-delay 2 --connect-timeout 30 -o "/tmp/bun/${bun_asset}" "$url"; \
    printf '%s  %s\n' "$bun_sha256" "/tmp/bun/${bun_asset}" | sha256sum -c -; \
    unzip -q "/tmp/bun/${bun_asset}" -d /tmp/bun/extracted; \
    cp "/tmp/bun/extracted/${bun_asset%.zip}/bun" /out/bun; \
    chmod 755 /out/bun; \
    rm -rf /tmp/bun

# ── Stage 3b: runtime Node.js & uv (for MCP servers & community plugins) ───
# Match debian:13-slim (Trixie) so Node links against the same glibc, and
# omit --platform=$BUILDPLATFORM so amd64/arm64 images receive native binaries.
# Pin the exact patch release: the floating `24-trixie-slim` tag moves on every
# Node minor/patch update, which changes the base layer digest and makes every
# copy of node/npm look new to clients. Pinning keeps the layer digest stable
# so only the copy is re-created, not the Node bits themselves.
FROM node:24.24.0-trixie-slim AS node-runtime
FROM ghcr.io/astral-sh/uv:0.13.7 AS uv-runtime

# ── Stage 4: runtime ───────────────────────────────────────────────────────
FROM debian:13-slim AS runtime

# ca-certificates: outbound HTTPS; curl: diagnostics; tzdata: TZ support;
# tini: PID 1 reaper that forwards SIGTERM to ai-toolbox-server;
# git + openssh-client: Git/monorepo plugin installs and source refreshes,
# Skills Git pulls, and non-interactive SSH clones;
# python3 + python3-venv: real system Python with venv/ensurepip for plugins
# and MCP servers (avoids slow first-run interpreter downloads).
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        ca-certificates curl tzdata tini python3 python3-venv git openssh-client \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd -g 65532 nonroot \
    && useradd -u 65532 -g 65532 -d /data/home -M -s /bin/sh nonroot \
    && mkdir -p /data /data/home /data/config /data/cache /data/xdg-data /data/state \
    && chown -R 65532:65532 /data

# Stable runtime layers first: COPY --link emits each one as an independent
# blob ahead of the frequently changing application layers below, so a code
# update only invalidates the Rust binaries and the UI assets, while clients
# reuse the Bun, Node, npm and uv layers from their local cache.
COPY --link --from=node-runtime /usr/local/bin/node /usr/local/bin/node
COPY --link --from=node-runtime /usr/local/lib/node_modules/npm /usr/local/lib/node_modules/npm
COPY --link --from=uv-runtime /uv /uvx /usr/local/bin/
COPY --link --from=bun-fetcher /out/bun /usr/local/bin/bun
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx \
    && ln -s /usr/bin/python3 /usr/local/bin/python

COPY --from=rust-builder /build/out/ai-toolbox-server /usr/local/bin/ai-toolbox-server
COPY --from=rust-builder /build/out/aitoolbox /usr/local/bin/aitoolbox
COPY --from=web-builder /build/dist-web /app/ui
COPY LICENSE NOTICE /app/
COPY licenses/ /app/licenses/

USER nonroot

ENV AI_TOOLBOX_DATA_DIR=/data \
    HOME=/data/home \
    XDG_CONFIG_HOME=/data/config \
    XDG_CACHE_HOME=/data/cache \
    XDG_DATA_HOME=/data/xdg-data \
    XDG_STATE_HOME=/data/state \
    AI_TOOLBOX_HOST=0.0.0.0 \
    AI_TOOLBOX_GATEWAY_PORT=37123 \
    AI_TOOLBOX_UI_DIR=/app/ui \
    AI_TOOLBOX_IS_DOCKER=1 \
    NPM_CONFIG_UPDATE_NOTIFIER=false \
    NPM_CONFIG_CACHE=/data/cache/npm \
    TZ=Asia/Shanghai

VOLUME ["/data"]
EXPOSE 37123 37124
WORKDIR /app

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD ["/usr/local/bin/ai-toolbox-server", "healthcheck"]

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/ai-toolbox-server"]
CMD ["serve"]
