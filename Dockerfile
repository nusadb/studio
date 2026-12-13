# syntax=docker/dockerfile:1
# NusaDB Studio in a container, shown on the host's display (X11, or Wayland through XWayland).
# See "Docker" in README.md for the docker run line.

# The build stage runs on the builder's own platform and cross-compiles for the target, so an
# image for the other architecture builds at native speed instead of under emulation.
FROM --platform=$BUILDPLATFORM rust:1.95.0-bookworm AS build
ARG TARGETARCH
RUN set -eu; \
    case "$TARGETARCH" in \
      amd64) triple=x86_64-unknown-linux-gnu; gnu=x86_64-linux-gnu; gcc=gcc-x86-64-linux-gnu ;; \
      arm64) triple=aarch64-unknown-linux-gnu; gnu=aarch64-linux-gnu; gcc=gcc-aarch64-linux-gnu ;; \
      *) echo "unsupported TARGETARCH: $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    dpkg --add-architecture "$TARGETARCH"; \
    apt-get update; \
    apt-get install -y --no-install-recommends pkg-config "$gcc" \
      "libc6-dev:$TARGETARCH" "libfontconfig1-dev:$TARGETARCH" "libxkbcommon-dev:$TARGETARCH"; \
    rm -rf /var/lib/apt/lists/*; \
    rustup target add "$triple"; \
    printf '%s %s\n' "$triple" "$gnu" > /target
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    set -eu; read -r triple gnu < /target; \
    cc_triple=$(echo "$triple" | tr '-' '_'); env_triple=$(echo "$cc_triple" | tr 'a-z' 'A-Z'); \
    export "CARGO_TARGET_${env_triple}_LINKER=${gnu}-gcc" "CC_${cc_triple}=${gnu}-gcc" "AR_${cc_triple}=${gnu}-ar" \
      PKG_CONFIG_ALLOW_CROSS=1 "PKG_CONFIG_LIBDIR=/usr/lib/${gnu}/pkgconfig:/usr/share/pkgconfig"; \
    cargo build --release --locked --target "$triple"; \
    install -m 0755 "target/$triple/release/nusadb-studio" /nusadb-studio

FROM debian:bookworm-slim
LABEL org.opencontainers.image.title="NusaDB Studio" \
      org.opencontainers.image.source="https://github.com/nusadb/studio" \
      org.opencontainers.image.licenses="Apache-2.0"
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates fonts-dejavu-core libfontconfig1 libfreetype6 \
      libxkbcommon0 libxkbcommon-x11-0 libx11-6 libx11-xcb1 libxcursor1 libxi6 libxrandr2 \
      libwayland-client0 libwayland-cursor0 libegl1 libgl1 \
 && rm -rf /var/lib/apt/lists/*
RUN useradd --create-home --uid 1000 studio \
 && install -d -o studio -g studio /home/studio/.config/nusadb-studio
COPY --from=build /nusadb-studio /usr/local/bin/nusadb-studio
USER studio
WORKDIR /home/studio
# The software renderer needs no GPU inside the container; unset it to use OpenGL.
ENV SLINT_BACKEND=winit-software
VOLUME ["/home/studio/.config/nusadb-studio"]
ENTRYPOINT ["nusadb-studio"]
