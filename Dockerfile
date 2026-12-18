FROM rust:1-bookworm AS builder

WORKDIR /usr/src/strealome

COPY Cargo.toml Cargo.lock ./

RUN mkdir -p src && \
    echo "fn main() {}" > src/main.rs && \
    touch src/lib.rs && \
    cargo build --release && \
    rm -rf src target/release/strealome* target/release/deps/strealome* target/release/deps/libstrealome* target/release/.fingerprint/strealome*

COPY src ./src

RUN cargo build --release

FROM debian:bookworm-slim AS final

RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates && \
    rm -rf /var/lib/apt/lists/*

WORKDIR /usr/local/bin

COPY --from=builder /usr/src/strealome/target/release/strealome .
COPY frontend ./frontend
RUN mkdir -p /usr/local/bin/res

EXPOSE 56657

ENTRYPOINT ["./strealome"]
