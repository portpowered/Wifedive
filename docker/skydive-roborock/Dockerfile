# skydive-roborock: the model drives the owner's Roborock through its camera, from a container.
#
# Build from the repository root:
#   docker build -f docker/skydive-roborock/Dockerfile -t skydive-roborock:<tag> .
#
# The image holds only the binary and CA certificates. No token, PIN, endpoint ID or Codex sign-in
# is baked in: both secrets are short-lived access tokens injected per run as read-only files, and
# the robot's settings are mounted at run time (docs/guides/skydive-cloud-vm.md):
#
#   /run/secrets/portos/token       the Port OS access token (`portos cloud token --export`)
#   /run/secrets/codex/auth.json    the ChatGPT sign-in, access_token and account_id only
#   /config                         read-only: robot.toml
#   /data                           volume: sessions and optional recordings
#
# Run it with a read-only root filesystem (`--read-only`): nothing is written outside /data.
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
 && strip target/release/skydive-roborock \
 && install -m 0755 target/release/skydive-roborock /skydive-roborock

FROM debian:bookworm-slim
# A fixed non-root user without a home directory: the root filesystem is read-only, and /data is
# the only place anything is written.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --no-create-home --home-dir /data --shell /usr/sbin/nologin --uid 10001 skydive \
 && mkdir -p /data /config /run/secrets/portos /run/secrets/codex \
 && chown skydive:skydive /data \
 && chmod 0755 /config /run/secrets/portos /run/secrets/codex
COPY --from=build /skydive-roborock /usr/local/bin/skydive-roborock
USER 10001:10001
WORKDIR /data
VOLUME ["/data"]
# Where Skydive reads the ChatGPT sign-in; the file itself is mounted at run time. Nothing in the
# environment is a secret.
ENV HOME=/data \
    CODEX_HOME=/run/secrets/codex
ENTRYPOINT ["skydive-roborock"]
CMD ["--help"]
