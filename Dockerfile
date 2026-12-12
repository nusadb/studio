# syntax=docker/dockerfile:1
# NusaDB Studio in a container, shown on the host's display (X11, or Wayland through XWayland).
# See "Docker" in README.md for the docker run line.

FROM rust:1.95.0-bookworm AS build
RUN apt-get update \
 && apt-get install -y --no-install-recommends libfontconfig1-dev libxkbcommon-dev \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
ARG CARGO_BUILD_JOBS
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    cargo build --release --locked \
 && install -m 0755 target/release/nusadb-studio /nusadb-studio

FROM debian:bookworm-slim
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
