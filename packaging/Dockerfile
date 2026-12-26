FROM rust:1.90-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY web/package.json web/package-lock.json ./web/
COPY web/dist ./web/dist
RUN cargo build --release --locked -p nr-server

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 --create-home router \
    && mkdir -p /data \
    && chown router:router /data
COPY --from=builder /src/target/release/rs-router /usr/local/bin/rs-router
USER router
ENV HOST=0.0.0.0 PORT=20130 DATA_DIR=/data
EXPOSE 20130
VOLUME ["/data"]
ENTRYPOINT ["/usr/local/bin/rs-router", "serve"]
