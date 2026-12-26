#!/usr/bin/env bash
# Builds the droid-runner image and its mocks from a clean commit, tests them, and uploads the image
# (docker/droid-runner/README.md, "Release"):
#
#   scripts/droid-runner-release.sh            build and test only
#   scripts/droid-runner-release.sh --push     and upload, then print the digest to deploy
#
# Runs on any x86-64 Linux machine with Docker, a Claude cloud session included, so that a release needs
# no paid build machine. The tag is main-<commit> for a commit on origin/main and candidate-<commit> for
# any other. Uploading needs a gcloud that is signed in to an account that may write to the registry.
#
# In a cloud session it also starts Docker, and lets the build out through the session's HTTPS proxy.
# The proxy's certificate is given to the compile stages only and is never in the image.
set -euo pipefail

registry=us-west1-docker.pkg.dev
image=$registry/project-c0c329ff-45f7-49e0-923/portos-pilot/droid-runner

push=
case "${1:-}" in
  "") ;;
  --push) push=1 ;;
  *) echo "usage: droid-runner-release.sh [--push]" >&2; exit 2 ;;
esac

cd "$(dirname "$0")/.."
[ "$(uname -sm)" = "Linux x86_64" ] || { echo "needs x86-64 Linux: the droid's voice is built for it" >&2; exit 1; }
[ -z "$(git status --porcelain)" ] || { echo "commit or remove your changes first: the image names its commit" >&2; exit 1; }

commit=$(git rev-parse HEAD)
git fetch --quiet origin main
if git merge-base --is-ancestor "$commit" FETCH_HEAD; then kind=main; else kind=candidate; fi
tag=$image:$kind-$commit

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

if ! docker info >/dev/null 2>&1; then
  if [ -z "${CLAUDE_CODE_REMOTE:-}" ]; then
    echo "start Docker first" >&2
    exit 1
  fi
  # The classic image store, so the size test measures what CI measures.
  nohup dockerd --feature containerd-snapshotter=false >/tmp/dockerd.log 2>&1 &
  for _ in $(seq 60); do
    docker info >/dev/null 2>&1 && break
    sleep 1
  done
  docker info >/dev/null || { tail -n 20 /tmp/dockerd.log >&2; exit 1; }
fi

build=(docker buildx build --load --provenance=false -f docker/droid-runner/Dockerfile
  --label "org.opencontainers.image.revision=$commit")
if [ -n "${CLAUDE_CODE_REMOTE:-}" ] && [ -n "${HTTPS_PROXY:-}" ]; then
  # The Dockerfile's own Rust image, plus the proxy's certificate and package sources over HTTPS (the
  # proxy takes no plain HTTP).
  rust=$(sed -n 's/^FROM \(rust:[^ ]*\) AS build$/\1/p' docker/droid-runner/Dockerfile)
  cp "${SSL_CERT_FILE:-/root/.ccr/ca-bundle.crt}" "$tmp/proxy.crt"
  cat >"$tmp/Dockerfile" <<EOF
FROM $rust
COPY proxy.crt /etc/proxy.crt
RUN sed -i 's|http://deb.debian.org|https://deb.debian.org|' /etc/apt/sources.list.d/* \
 && echo 'Acquire::https::CAInfo "/etc/proxy.crt";' > /etc/apt/apt.conf.d/99proxy
ENV CARGO_HTTP_CAINFO=/etc/proxy.crt
EOF
  docker buildx build --load --provenance=false -t droid-runner-rust:proxy "$tmp"
  build+=(--network host --allow network.host --build-context "$rust=docker-image://droid-runner-rust:proxy"
    --build-arg HTTPS_PROXY --build-arg "https_proxy=$HTTPS_PROXY" --build-arg NO_PROXY)
fi

# One after the other: the mocks reuse what the runner compiled.
"${build[@]}" --target runner -t "$tag" .
"${build[@]}" --target mock -t "droid-mock:$commit" .
scripts/droid-runner-container-test.sh "$tag" "droid-mock:$commit" 200

if [ -z "$push" ]; then
  echo "built and tested $tag (not uploaded)"
  exit 0
fi

# Sessions preset a placeholder token that gcloud would use instead of the account.
if [ "${CLOUDSDK_AUTH_ACCESS_TOKEN:-}" = proxy-injected ]; then unset CLOUDSDK_AUTH_ACCESS_TOKEN; fi
export DOCKER_CONFIG=$tmp/docker
gcloud auth print-access-token | docker login --username oauth2accesstoken --password-stdin "https://$registry" >/dev/null 2>&1
docker push "$tag"
echo "uploaded $(docker inspect --format '{{index .RepoDigests 0}}' "$tag")"
