FROM rust:1.75-bookworm AS builder
WORKDIR /app

# Build dependency graph first for better layer caching
COPY Cargo.toml Cargo.toml
COPY src src
RUN cargo build --release

FROM debian:bookworm-slim AS runtime
WORKDIR /app

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates yt-dlp \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /app/target/release/guess_the_song_backend /usr/local/bin/guess_the_song_backend

RUN mkdir -p /app/songs_cache

ENV PORT=8080
EXPOSE 8080

CMD ["/usr/local/bin/guess_the_song_backend"]
