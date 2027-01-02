FROM rust:1-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock CHANGELOG.md ./
COPY crates ./crates
COPY web/dist ./web/dist
RUN cargo build --release --locked -p busbar-server

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home busbar \
    && mkdir -p /data \
    && chown busbar:busbar /data
COPY --from=builder /src/target/release/busbar /usr/local/bin/busbar
USER busbar
ENV HOST=0.0.0.0 PORT=20128 DATA_DIR=/data
EXPOSE 20128
VOLUME ["/data"]
ENTRYPOINT ["/usr/local/bin/busbar", "serve"]
