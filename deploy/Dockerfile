FROM rust:1.93.1-bookworm AS compile
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY protocol protocol
COPY host host
COPY relay relay
COPY desktop/src-tauri desktop/src-tauri
RUN cargo build --locked --release -p rill-relay

FROM debian:bookworm-slim
COPY --from=compile /build/target/release/rill-relay /usr/local/bin/rill-relay
USER 65534:65534
ENTRYPOINT ["/usr/local/bin/rill-relay"]
