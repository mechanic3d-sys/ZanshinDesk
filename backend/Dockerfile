# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS builder
WORKDIR /app

# Build dependencies first; migrations are embedded at compile time by sqlx::migrate!.
COPY Cargo.toml Cargo.lock ./
COPY migrations ./migrations
COPY src ./src
RUN cargo build --release --locked

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home-dir /nonexistent --shell /usr/sbin/nologin zanshin

COPY --from=builder /app/target/release/zanshin-backend /usr/local/bin/zanshin-backend
USER zanshin
EXPOSE 8080

ENV BIND_ADDR=0.0.0.0:8080 \
    RUST_LOG=zanshin_backend=info,tower_http=info

ENTRYPOINT ["/usr/local/bin/zanshin-backend"]
