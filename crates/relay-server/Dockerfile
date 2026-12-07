# Build from the repository root:
#   docker build -f crates/relay-server/Dockerfile -t relay-server .
FROM rust:1.91-bookworm AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked -p relay-server

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/relay-server /usr/local/bin/app
WORKDIR /
EXPOSE 8080/udp
EXPOSE 8081/tcp
ENTRYPOINT ["/usr/local/bin/app"]
