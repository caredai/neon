#!/usr/bin/env bash
# Steps of .github/workflows/pigeon-ci.yml. Each subcommand runs on the runner
# and does its work in Neon's build-tools image, as the image's `nonroot`
# user (uid 1000), with the checkout at /work/neon and the build directory
# /mnt/build at /build: the same layout as the build container described in
# Pigeon's AGENTS.md.
set -euo pipefail

BUILD=/mnt/build
# PACK is the build output handed from the build job to the regress jobs, in a
# directory the runner user owns (/mnt belongs to root).
PACK=/mnt/pack/neon-build.tar.zst
IMAGE=${BUILD_TOOLS_IMAGE:-ghcr.io/neondatabase/build-tools:pinned-bookworm}
WORKSPACE=${GITHUB_WORKSPACE:-$PWD}

# in_container SCRIPT: run SCRIPT with bash in the build-tools image. The
# image's user owns the checkout and the build directory while it runs; the
# runner's user gets them back afterwards, for the cache and artifact actions.
in_container() {
  sudo chown -R 1000:1000 "$WORKSPACE" "$BUILD"
  local rc=0
  # seccomp=unconfined: the pageserver uses io_uring, which Docker's default
  # profile blocks. memlock: tokio-epoll-uring accounts its rings as locked
  # memory. --init reaps the processes the tests leave behind.
  docker run --rm --init \
    --security-opt seccomp=unconfined \
    --ulimit memlock=67108864:67108864 --shm-size=512mb \
    -v "$WORKSPACE":/work/neon -v "$BUILD":/build -w /work/neon \
    -e CARGO_TARGET_DIR=/build/cargo-target -e CARGO_HOME=/build/cargo-home \
    -e POSTGRES_INSTALL_DIR=/build/neon/pg_install \
    -e CARGO_BUILD_FLAGS -e PG_VERSION -e SPLITS -e SPLIT_GROUP -e CI \
    --user nonroot "$IMAGE" bash -euo pipefail -c "$1" || rc=$?
  sudo chown -R "$(id -u):$(id -g)" "$WORKSPACE" "$BUILD"
  return $rc
}

# Links the build and the tests expect (see AGENTS.md): the workspace's build/
# and pg_install/, and pg_install/../build/v<N> for test_pg_regress.
LINKS='ln -sfn /build/neon /work/neon/build
ln -sfn /build/neon/pg_install /work/neon/pg_install
mkdir -p /build/neon/build
ln -sfn ../v17 /build/neon/build/v17
ln -sfn ../v19 /build/neon/build/v19'

case "${1:?subcommand}" in
prepare)
  # The images and the Rust target directory (about 16 GB) need more than the
  # free space on the root disk; drop toolchains this workflow does not use.
  sudo rm -rf /usr/share/dotnet /usr/local/lib/android /opt/ghc /opt/hostedtoolcache/CodeQL || true
  sudo mkdir -p "$BUILD" "$(dirname "$PACK")"
  sudo chown "$(id -u):$(id -g)" "$BUILD" "$(dirname "$PACK")"
  df -h / /mnt
  docker pull -q "$IMAGE"
  ;;
build)
  in_container "$LINKS
    mold -run make -j\$(nproc) -s BUILD_TYPE=release BUILD_DIR=/build/neon \
      NEON_CARGO_ARTIFACT_TARGET_DIR=/build/cargo-target/release \
      CARGO_BUILD_FLAGS=\"\$CARGO_BUILD_FLAGS\"
    /build/neon/pg_install/v19/bin/postgres --version
    /build/neon/pg_install/v17/bin/postgres --version"
  ;;
unit)
  # test_real_gcs/s3/azure need real buckets.
  in_container "$LINKS
    export LD_LIBRARY_PATH=/build/neon/pg_install/v17/lib
    mold -run cargo nextest run --release \$CARGO_BUILD_FLAGS --workspace \
      -E 'not binary(test_real_gcs) and not test(test_real_s3) and not test(test_real_azure)'"
  ;;
pack)
  # The binaries, the PostgreSQL installations and the test programs that
  # test_runner takes from the build tree.
  cd "$BUILD"
  {
    echo neon/pg_install
    find neon/v17 neon/v19 \( -path '*/src/test/regress/*.so' -o -path '*/src/test/regress/pg_regress' \
      -o -path '*/src/test/isolation/isolationtester' -o -path '*/src/test/isolation/pg_isolation_regress' \) -type f
    find cargo-target/release -maxdepth 1 -type f -executable
  } >/tmp/pack.list
  tar -c -T /tmp/pack.list | zstd -T0 -3 -q -o "$PACK"
  ls -lh "$PACK"
  ;;
unpack)
  sudo chown "$(id -u):$(id -g)" "$BUILD"
  zstd -dc "$PACK" | tar -x -C "$BUILD"
  rm "$PACK"
  ;;
regress)
  rc=0
  in_container "$LINKS
    export PATH=\$HOME/.pyenv/shims:\$PATH POETRY_VIRTUALENVS_PATH=/build/poetry-venvs \
      POETRY_CACHE_DIR=/build/poetry-cache NEON_BIN=/build/cargo-target/release \
      POSTGRES_DISTRIB_DIR=/build/neon/pg_install DEFAULT_PG_VERSION=\$PG_VERSION \
      BUILD_TYPE=release TEST_OUTPUT=/build/test_output
    poetry install --no-root -q
    ./scripts/pytest test_runner/regress -n4 --dist=loadgroup \
      --splits \$SPLITS --group \$SPLIT_GROUP --reruns 1 -q" || rc=$?
  if [ $rc -ne 0 ] && [ -d "$BUILD/test_output" ]; then
    (cd "$BUILD" && find test_output -type f \( -name '*.log' -o -name '*.stdout' -o -name '*.stderr' \
      -o -name 'regression.diffs' -o -name '*.out' \) -size -20M -print0 |
      tar -c --null -T - | zstd -T0 -q -o "$BUILD/test_output.tar.zst") || true
  fi
  exit $rc
  ;;
*)
  echo "unknown subcommand $1" >&2
  exit 2
  ;;
esac
