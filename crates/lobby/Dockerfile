# Build from the repository root:
#   docker build -f crates/lobby/Dockerfile -t lobby .
FROM rust:1.91-bookworm AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked -p nodetunnel-lobby -p nodetunnel-ticket

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/lobby /usr/local/bin/lobby
# For `docker run --entrypoint nodetunnel-ticket <image> keygen`.
COPY --from=builder /app/target/release/nodetunnel-ticket /usr/local/bin/nodetunnel-ticket
VOLUME /data
ENV DATABASE_URL=sqlite:///data/lobby.db
EXPOSE 8090/tcp
ENTRYPOINT ["/usr/local/bin/lobby"]
