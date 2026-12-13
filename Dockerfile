# syntax=docker/dockerfile:1
#
# Remvia-Server (Signaling, Relay, Konten, Web-Oberfläche).
# Der Agent läuft auf den Geräten selbst, nicht im Container.
#
# Multi-Arch: Der Build läuft immer nativ auf der Build-Plattform und
# cross-kompiliert bei Bedarf (amd64 ↔ arm64), ohne Emulation.
#   docker buildx build --platform linux/amd64,linux/arm64 .

FROM --platform=$BUILDPLATFORM rust:1-slim-trixie AS build
ARG BUILDARCH
ARG TARGETARCH
RUN set -eux; \
    case "$TARGETARCH" in \
      amd64) t=x86_64-unknown-linux-gnu; gcc=x86-64-linux-gnu; pkg="gcc-x86-64-linux-gnu libc6-dev-amd64-cross" ;; \
      arm64) t=aarch64-unknown-linux-gnu; gcc=aarch64-linux-gnu; pkg="gcc-aarch64-linux-gnu libc6-dev-arm64-cross" ;; \
      *) echo "Plattform $TARGETARCH wird nicht unterstützt" >&2; exit 1 ;; \
    esac; \
    echo "$t" > /rust-target; \
    if [ "$BUILDARCH" != "$TARGETARCH" ]; then \
      apt-get update; apt-get install -y --no-install-recommends $pkg; rm -rf /var/lib/apt/lists/*; \
      rustup target add "$t"; \
      T=$(echo "$t" | tr 'a-z-' 'A-Z_'); t_=$(echo "$t" | tr '-' '_'); \
      { echo "export CARGO_TARGET_${T}_LINKER=$gcc-gcc"; \
        echo "export CC_${t_}=$gcc-gcc"; \
        echo "export AR_${t_}=$gcc-ar"; } > /cross-env; \
    else \
      : > /cross-env; \
    fi
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
# sharing=locked: amd64 und arm64 bauen parallel und würden sonst gleichzeitig
# dieselben Crates in den gemeinsamen Registry-Cache entpacken (os error 17).
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=remvia-target-$TARGETARCH,target=/src/target \
    set -eux; . /cross-env; t=$(cat /rust-target); \
    cargo build --release --locked -p remvia-server --target "$t"; \
    mkdir -p /out/data; cp "target/$t/release/remvia-server" /out/

# Laufzeit ohne RUN-Schritte, damit kein Emulator nötig ist. TLS-Wurzeln
# (OIDC) bringt der Server selbst mit (webpki-roots).
FROM debian:trixie-slim
COPY --from=build /out/remvia-server /usr/local/bin/remvia-server
COPY --from=build --chown=10001:10001 /out/data /data
COPY web /app/web
WORKDIR /app
ENV REMVIA_LISTEN=0.0.0.0:8080 \
    REMVIA_DATA_DIR=/data \
    REMVIA_WEB_DIR=/app/web
USER 10001:10001
VOLUME /data
EXPOSE 8080
ENTRYPOINT ["remvia-server"]
