# skydive-roborock: the model drives the owner's Roborock through its camera, from a container.
#
# Build from the repository root:
#   docker build -f docker/skydive-roborock/Dockerfile -t skydive-roborock .
#
# The image holds only the binary and CA certificates. No token, PIN, endpoint ID or Codex sign-in
# is baked in: the Port OS link and Codex's auth.json are mounted at run time (see README.md).
# It needs outbound connections only (Port OS Cloud and chatgpt.com over HTTPS, WebRTC media over
# UDP, STUN); it listens on no port.
#
# OpenH264 is built from its bundled source, which Cisco's H.264 patent licence does not cover
# (design section 11.1): the image is for the owner's own use.

FROM rust:1.100-slim-bookworm AS build
# C and C++ for OpenH264 and libopus (built from source by their crates), CMake for libopus, NASM
# for OpenH264's assembly.
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential cmake nasm pkg-config \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p skydive-roborock --bin skydive-roborock \
 && install -m 0755 target/release/skydive-roborock /skydive-roborock

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home --uid 10001 skydive \
 && mkdir -p /portos /codex \
 && chown skydive:skydive /portos /codex
COPY --from=build /skydive-roborock /usr/local/bin/skydive-roborock
USER skydive
# Where the mounts go: the Port OS home (only its private/cloud directory, the link) and Codex's.
ENV PORTOS_HOME=/portos \
    CODEX_HOME=/codex
ENTRYPOINT ["skydive-roborock"]
CMD ["--help"]
