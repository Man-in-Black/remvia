# syntax=docker/dockerfile:1
#
# Remvia-Server (Signaling, Relay, Konten, Web-Oberfläche).
# Der Agent läuft auf den Geräten selbst, nicht im Container.

FROM rust:1-slim-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p remvia-server \
 && cp target/release/remvia-server /usr/local/bin/remvia-server

FROM debian:trixie-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --home-dir /data --shell /usr/sbin/nologin remvia \
 && mkdir /data && chown remvia:remvia /data
COPY --from=build /usr/local/bin/remvia-server /usr/local/bin/remvia-server
COPY web /app/web
WORKDIR /app
ENV REMVIA_LISTEN=0.0.0.0:8080 \
    REMVIA_DATA_DIR=/data \
    REMVIA_WEB_DIR=/app/web
USER remvia
VOLUME /data
EXPOSE 8080
ENTRYPOINT ["remvia-server"]
