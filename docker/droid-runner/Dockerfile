# droid-runner: one run of a droid, an AI agent that drives one device (README.md beside this file).
#
# Build from the root of a clean checkout:
#   docker build -f docker/droid-runner/Dockerfile -t droid-runner:<tag> .
#   docker build -f docker/droid-runner/Dockerfile --target mock -t droid-mock:<tag> .
#
# The image holds only the binary on distroless (glibc, libstdc++, CA certificates): no shell, no key
# and no mock. Everything a run needs comes in environment variables. It makes outbound connections
# only and listens on no port. Run it with a read-only root filesystem: it writes in /tmp and in the
# agent's folder, mounted below /agents.
#
# OpenH264 is built from its bundled source, which Cisco's H.264 patent licence does not cover.

FROM rust:1.100-slim-bookworm AS build
# C and C++ for OpenH264 and libopus (built from source by their crates), CMake for libopus, NASM
# for OpenH264's assembly.
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential cmake nasm pkg-config \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p droid-runner --bin droid-runner \
 && install -m 0755 -s target/release/droid-runner /droid-runner

# The mocks are built after, on their own: nothing of theirs is in the runner.
FROM build AS build-mock
RUN cargo build --release --locked -p portos-testkit --features droid --bin droid-mock \
 && install -m 0755 -s target/release/droid-mock /droid-mock

# Distroless has no shell, so the folder and its owner are made here and copied in.
FROM debian:bookworm-slim AS skeleton
RUN mkdir -p /skel/agents && chown 10001:10001 /skel/agents

FROM gcr.io/distroless/cc-debian12:latest AS mock
COPY --from=skeleton /skel/ /
COPY --from=build-mock /droid-mock /usr/local/bin/droid-mock
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/droid-mock"]

# The last stage is the image a plain build makes.
FROM gcr.io/distroless/cc-debian12:latest AS runner
COPY --from=skeleton /skel/ /
COPY --from=build /droid-runner /usr/local/bin/droid-runner
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/droid-runner"]
CMD ["serve"]
