FROM rust:1.90-bookworm AS builder
WORKDIR /app

# Build dependency graph first for better layer caching
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN cargo build --release --locked

FROM python:3.13-slim-bookworm AS runtime
WORKDIR /app

# The yt-dlp packaged by debian is too old to work with youtube.
# It also needs a javascript runtime (deno).
RUN pip install --no-cache-dir "yt-dlp[default,deno]"

COPY --from=builder /app/target/release/guess_the_song_backend /usr/local/bin/guess_the_song_backend

RUN mkdir -p /app/songs_cache

ENV PORT=8080
EXPOSE 8080

CMD ["/usr/local/bin/guess_the_song_backend"]
