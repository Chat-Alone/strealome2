FROM rust:1-bookworm AS builder

WORKDIR /usr/src/strealome

COPY Cargo.toml Cargo.lock ./

RUN mkdir -p src && \
    echo "fn main() {}" > src/main.rs && \
    touch src/lib.rs && \
    cargo build --release && \
    cargo clean --release -p strealome && \
    rm -rf src

COPY src ./src

RUN cargo build --release

FROM debian:bookworm-slim AS final

RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates && \
    rm -rf /var/lib/apt/lists/*

WORKDIR /usr/local/bin

COPY --from=builder /usr/src/strealome/target/release/strealome .
COPY frontend ./frontend
RUN mkdir -p /usr/local/bin/res && \
    ./strealome --help | grep -q -- "--jwt-secret"

EXPOSE 56657

ENTRYPOINT ["./strealome"]
