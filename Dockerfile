# UI stage: the web GUI is built here so the Rust stage can embed ui/dist.
# Node is confined to this stage and never reaches the runtime image.
#
# Only `ui/` is copied in. The UI build's metric view check (panels.test.ts)
# reads the committed ui/src/generated/metrics.json, which the Rust test
# metric_ids_are_current keeps current, so this stage needs no Rust source.
FROM node:22-bookworm-slim AS ui
WORKDIR /repo
COPY ui/package.json ui/package-lock.json* ui/
RUN cd ui && npm ci --no-audit --no-fund
COPY ui/ ui/
RUN cd ui && npm run build

# Build stage: cargo-chef caches the dependency layer so source edits do not
# trigger a full rebuild of the dependency tree.
#
# The build and runtime stages MUST target the same Debian release: the binary
# links against the build stage's glibc and the distroless runtime provides the
# runtime one. `rust:1.97-slim` is a moving tag that follows Debian's current
# release, so it is pinned to bookworm here to match cc-debian12. If you bump
# one side, bump the other.
FROM rust:1.100-slim-bookworm AS chef
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake \
    && rm -rf /var/lib/apt/lists/*
RUN cargo install cargo-chef --locked --version 0.1.79
WORKDIR /build

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /build/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json
COPY . .
COPY --from=ui /repo/ui/dist ./ui/dist
# The UI was already built by the dedicated Node stage above; this stage has
# no npm, and build.rs would otherwise try to run it and fail the build.
ENV BEACON_SKIP_UI_BUILD=1
# The commit the image is built from, for /metrics' beacon_build_info, the
# startup log and `beacon --version`. `.git` never reaches this build
# context, so it is passed in:
#   docker build --build-arg BEACON_COMMIT=$(git rev-parse --short=12 HEAD) .
# Without it the build reads "unknown". Declared after `cargo chef cook` so a
# new commit does not invalidate the cached dependency layer.
ARG BEACON_COMMIT
RUN cargo build --release --bin beacon
# Create the data directory here so it can be copied into the distroless
# runtime with the right ownership: that image has no shell to mkdir or chown
# in place, and Docker seeds a fresh volume from the image's directory at this
# path, including its ownership. Without this, a fresh volume is created
# root:root and the nonroot user cannot open the database.
RUN mkdir -p /var/lib/beacon /etc/beacon

# Runtime stage: distroless, non-root, no shell.
FROM gcr.io/distroless/cc-debian12:nonroot
ARG BEACON_COMMIT
ARG BEACON_VERSION=0.1.0
LABEL org.opencontainers.image.source="https://github.com/sairen-industries/beacon" \
      org.opencontainers.image.description="Self-hosted monitor for websites, servers and scheduled jobs" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.revision="${BEACON_COMMIT}" \
      org.opencontainers.image.version="${BEACON_VERSION}"
COPY --from=builder /build/target/release/beacon /usr/local/bin/beacon
COPY --from=builder --chown=nonroot:nonroot /var/lib/beacon /var/lib/beacon
COPY --from=builder --chown=nonroot:nonroot /etc/beacon /etc/beacon
# Writable paths; everything else can be a read-only rootfs.
VOLUME ["/var/lib/beacon", "/etc/beacon"]
USER nonroot:nonroot
ENTRYPOINT ["/usr/local/bin/beacon"]
CMD ["--config", "/etc/beacon/beacon.toml"]
# distroless has no shell and no curl, so the HEALTHCHECK runs the binary
# itself in a small self-check mode (see --health-check in main.rs) rather
# than a shell command. It asks readiness (/api/ready: the store can read and
# write, and no probe task has died), so the container turns unhealthy on
# either; /api/health stays the always-ok liveness endpoint. It dials
# loopback on the BEACON_LISTEN port (8080 by default), in that address's
# family, since it runs inside this same container. It sees only the
# environment, so set the address with BEACON_LISTEN (not a --listen
# argument), and use a wildcard or loopback address: a specific IP is not
# reachable on loopback.
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
  CMD ["/usr/local/bin/beacon", "--health-check"]
