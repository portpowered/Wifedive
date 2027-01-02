# droid-runner: one run of a droid, an AI agent that drives one device (README.md beside this file).
#
# Build from the root of a clean checkout:
#   docker build -f docker/droid-runner/Dockerfile -t droid-runner:<tag> .
#   docker build -f docker/droid-runner/Dockerfile --target mock -t droid-mock:<tag> .
#
# The image holds only the binary, its voice (/opt/voice) and the builder of a droid's own apps (/opt/builder) on distroless (glibc, libstdc++, CA
# certificates): no shell of its own (the builder's is for its sandboxes), no key and no mock. Everything a run needs comes in environment variables.
# It makes outbound connections only and listens on no port. Run it with a read-only root filesystem:
# it writes in /tmp and in the agent's folder, mounted below /agents.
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

# The droid's voice: Kyutai's Pocket TTS, its program and its English model with 7 million parameters.
# What is downloaded is pinned: the source and the model by checksum here, the crates by the source's
# Cargo.lock. The program is the Rust one in the PyPI source package; it needs
# a CPU with AVX2 (x86-64-v3).
FROM rust:1.100-slim-bookworm AS voice
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential cmake pkg-config \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
ADD --checksum=sha256:bf3eb338bc5f80793afcff438cbbde33c62b8d1d43f7188a74df8b64c620a6fd \
  https://files.pythonhosted.org/packages/03/a5/e787a6b68ad100c1f33539e3f9108b32a08d65d94d18996927a3562cdd38/pocket_tts-4.0.1.tar.gz pocket-tts.tar.gz
RUN tar -xzf pocket-tts.tar.gz --strip-components=1 \
 && mkdir -p /opt/voice \
 && (cd rust && cargo build --release --locked --bin pocket-tts) \
 && install -m 0755 -s rust/target/release/pocket-tts /opt/voice/pocket-tts \
 && install -m 0644 LICENSE /opt/voice/LICENSE.pocket-tts \
 && sed -E 's|hf://[^ ]*/([^/@ ]+)@[0-9a-f]+|/opt/voice/\1|' pocket_tts/config/english_7m_2026-10.yaml > /opt/voice/model.yaml \
 && grep -q ': /opt/voice/model.safetensors$' /opt/voice/model.yaml \
 && grep -q ': /opt/voice/tokenizer.model$' /opt/voice/model.yaml \
 && ! grep -q '://' /opt/voice/model.yaml
# The weights are the ones that cannot clone a voice.
ADD --chmod=0644 --checksum=sha256:aea704a2989277c1a700abc16fb1442cb6baa2fa9ad32251ef7a5f91e4eb7d58 \
  https://huggingface.co/kyutai/pocket-tts-without-voice-cloning/resolve/0fc18535ef60b43603130f82832a2b6dbbe6b04b/languages/english_7m_2026-10/model.safetensors /opt/voice/model.safetensors
ADD --chmod=0644 --checksum=sha256:d461765ae179566678c93091c5fa6f2984c31bbe990bf1aa62d92c64d91bc3f6 \
  https://huggingface.co/kyutai/pocket-tts-without-voice-cloning/resolve/0fc18535ef60b43603130f82832a2b6dbbe6b04b/languages/english_7m_2026-10/tokenizer.model /opt/voice/tokenizer.model
ADD --chmod=0644 --checksum=sha256:659cacbfcd15cb49a3ccdb0d32b5f9507e370671ff95f3c172e255906cd8af88 \
  https://huggingface.co/kyutai/pocket-tts-without-voice-cloning/resolve/0fc18535ef60b43603130f82832a2b6dbbe6b04b/languages/english_7m_2026-10/embeddings/marius.safetensors /opt/voice/voice.safetensors
COPY docker/droid-runner/VOICE-CREDITS.md /opt/voice/CREDITS.md

# The builder of a droid's own apps (README.md, "Own apps"): OpenAI's Codex app server, which runs beside the droid, and
# in root the small system that its commands find in their sandbox. The server is OpenAI's own build, pinned by checksum.
# Moving it to another version: crates/droid-runner/tests/builder.rs, the last test.
FROM build AS builder
RUN apt-get update \
 && apt-get install -y --no-install-recommends busybox-static \
 && rm -rf /var/lib/apt/lists/*
RUN cargo build --release --locked -p droid-own --bin apptest \
 && strip -o /apptest target/release/apptest \
 && docker/droid-runner/builder-root.sh /opt/builder/root /bin/busybox /apptest
ADD --checksum=sha256:254a2eaf34565c5eb0eabe235a0a190ac5e7e60d177350a2c9deb01ef474bb1b \
  https://github.com/openai/codex/releases/download/rust-v0.175.0/codex-app-server-x86_64-unknown-linux-musl.tar.gz /codex.tar.gz
RUN tar -xzf /codex.tar.gz -C /opt/builder \
 && mv /opt/builder/codex-app-server-x86_64-unknown-linux-musl /opt/builder/codex-app-server \
 && chmod 0755 /opt/builder/codex-app-server
COPY docker/droid-runner/BUILDER-CREDITS.md /opt/builder/CREDITS.md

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
COPY --from=voice /opt/voice /opt/voice
# The sandboxes of Cloud Run start only from a system that belongs to the user of the container.
COPY --from=builder --chown=10001:10001 /opt/builder /opt/builder
COPY --from=build /droid-runner /usr/local/bin/droid-runner
ENV VOICE_FOLDER=/opt/voice BUILDER_FOLDER=/opt/builder
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/droid-runner"]
CMD ["serve"]
