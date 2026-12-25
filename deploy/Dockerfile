# Multi-stage production image bundling Rust WVP server, isolated vendor worker,
# operational CLI tools (stress/migrate/parity), and built Shadcn Admin web UI.

FROM node:22-alpine AS web-builder
WORKDIR /app/web
COPY web/package.json web/pnpm-lock.yaml ./
RUN corepack enable && pnpm install --frozen-lockfile
COPY web/ ./
RUN pnpm run build

FROM rust:1.86-bookworm AS rust-builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
RUN cargo build --release --locked \
    --bin wvp-server \
    --bin wvp-vendor-worker \
    --bin wvp-stress \
    --bin wvp-migrate \
    --bin wvp-parity

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=rust-builder /app/target/release/wvp-server /usr/local/bin/wvp-server
COPY --from=rust-builder /app/target/release/wvp-vendor-worker /usr/local/bin/wvp-vendor-worker
COPY --from=rust-builder /app/target/release/wvp-stress /usr/local/bin/wvp-stress
COPY --from=rust-builder /app/target/release/wvp-migrate /usr/local/bin/wvp-migrate
COPY --from=rust-builder /app/target/release/wvp-parity /usr/local/bin/wvp-parity
COPY --from=web-builder /app/web/dist /app/web/dist
RUN mkdir -p /app/data
ENV WVP_HTTP_LISTEN=0.0.0.0:18080 \
    WVP_VENDOR_WORKER_BIN=/usr/local/bin/wvp-vendor-worker
EXPOSE 18080 5060/udp 5060/tcp
HEALTHCHECK --interval=15s --timeout=3s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:18080/healthz || exit 1
CMD ["wvp-server"]
