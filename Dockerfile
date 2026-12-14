# Multi-stage build for hivedexd (~25 MB runtime image)
FROM rust:1-slim-bookworm AS builder

WORKDIR /build
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config ca-certificates && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --release --bin hivedexd

FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl && rm -rf /var/lib/apt/lists/* \
    && useradd -m -u 1000 hivedex

COPY --from=builder /build/target/release/hivedexd /usr/local/bin/hivedexd

RUN mkdir -p /data && chown -R hivedex:hivedex /data
USER hivedex

VOLUME ["/data"]
EXPOSE 8080

ENV HIVEDEX_DATA_DIR=/data
ENV HIVEDEX_BIND=0.0.0.0:8080

HEALTHCHECK --interval=15s --timeout=5s --retries=3 \
  CMD curl -fsS http://127.0.0.1:8080/health || exit 1

ENTRYPOINT ["/usr/local/bin/hivedexd"]
