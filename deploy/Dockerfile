# Multi-stage production image bundling Rust WVP server, isolated vendor worker,
# operational CLI tools (stress/migrate/parity), FFmpeg transcode runtime,
# and built Shadcn Admin web UI.

FROM node:22-alpine AS web-builder
ARG NPM_REGISTRY=https://registry.npmmirror.com
WORKDIR /app/web
COPY web/package.json web/pnpm-lock.yaml ./
RUN npm install -g pnpm@10 --registry="${NPM_REGISTRY}" \
    && pnpm config set registry "${NPM_REGISTRY}" \
    && pnpm install --frozen-lockfile
COPY web/ ./
RUN pnpm run build

FROM rust:bookworm AS rust-builder
ARG CARGO_MIRROR=tuna
WORKDIR /app
RUN mkdir -p /usr/local/cargo && case "${CARGO_MIRROR}" in \
      tuna) printf '[source.crates-io]\nreplace-with = "tuna"\n[source.tuna]\nregistry = "sparse+https://mirrors.tuna.tsinghua.edu.cn/crates.io-index/"\n[net]\ngit-fetch-with-cli = true\n' > /usr/local/cargo/config.toml ;; \
      ustc) printf '[source.crates-io]\nreplace-with = "ustc"\n[source.ustc]\nregistry = "sparse+https://mirrors.ustc.edu.cn/crates.io-index/"\n[net]\ngit-fetch-with-cli = true\n' > /usr/local/cargo/config.toml ;; \
      rsproxy) printf '[source.crates-io]\nreplace-with = "rsproxy-sparse"\n[source.rsproxy-sparse]\nregistry = "sparse+https://rsproxy.cn/index/"\n[net]\ngit-fetch-with-cli = true\n' > /usr/local/cargo/config.toml ;; \
    esac
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo build --release --locked \
      --bin wvp-server \
      --bin wvp-vendor-worker \
      --bin wvp-onvif-relay \
      --bin wvp-stress \
      --bin wvp-migrate \
      --bin wvp-parity \
    && mkdir -p /out \
    && cp /app/target/release/wvp-server \
          /app/target/release/wvp-vendor-worker \
          /app/target/release/wvp-onvif-relay \
          /app/target/release/wvp-stress \
          /app/target/release/wvp-migrate \
          /app/target/release/wvp-parity /out/

FROM debian:bookworm-slim AS runtime
ARG APT_MIRROR=mirrors.tuna.tsinghua.edu.cn
RUN if [ -n "${APT_MIRROR}" ]; then \
      sed -i "s|deb.debian.org|${APT_MIRROR}|g; s|security.debian.org|${APT_MIRROR}|g" /etc/apt/sources.list.d/debian.sources 2>/dev/null || true; \
    fi \
    && apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl ffmpeg \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=rust-builder /out/wvp-server /usr/local/bin/wvp-server
COPY --from=rust-builder /out/wvp-vendor-worker /usr/local/bin/wvp-vendor-worker
COPY --from=rust-builder /out/wvp-onvif-relay /usr/local/bin/wvp-onvif-relay
COPY --from=rust-builder /out/wvp-stress /usr/local/bin/wvp-stress
COPY --from=rust-builder /out/wvp-migrate /usr/local/bin/wvp-migrate
COPY --from=rust-builder /out/wvp-parity /usr/local/bin/wvp-parity
COPY --from=web-builder /app/web/dist /app/web/dist
RUN mkdir -p /app/data
ENV WVP_HTTP_LISTEN=0.0.0.0:18080 \
    WVP_VENDOR_WORKER_BIN=/usr/local/bin/wvp-vendor-worker \
    WVP_FFMPEG_BIN=/usr/bin/ffmpeg
EXPOSE 18080 5060/udp 5060/tcp
HEALTHCHECK --interval=15s --timeout=3s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:18080/healthz || exit 1
CMD ["wvp-server"]
