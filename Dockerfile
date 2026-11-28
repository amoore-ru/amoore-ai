# amoore-ai-rust — сборка для Render (Docker). Root Directory пустой, Dockerfile Path = Dockerfile.
# rust:1.88 — нужен для зависимостей с edition2024; только стабильный Rust, nightly не требуется.
# Обе стадии на bookworm, чтобы версия glibc у сборки и у запуска совпадала.
FROM rust:1.88-slim-bookworm AS builder
WORKDIR /app
# Cargo.lock подхватится, если лежит в репозитории; если нет — cargo создаст его при сборке
COPY Cargo.toml Cargo.lock* ./
COPY src ./src
# Если Cargo.lock нет в репозитории, cargo берёт только такие версии зависимостей, которые собираются на заявленном rust-version (1.88)
ENV CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS=fallback
RUN cargo build --release

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/amoore-ai-rust /usr/local/bin/amoore-ai-rust
ENV RUST_LOG=info
# PORT выставляет Render; по умолчанию бот слушает 10000
CMD ["amoore-ai-rust"]
