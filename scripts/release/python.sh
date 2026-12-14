#!/usr/bin/env bash
# Build one sdist, then three wheels per platform, and install them without PyPI.
set -euo pipefail
cd "$(dirname "$0")/../.."
stage=${1:?use sdist, wheels or test}
dist=${2:-dist}
mkdir -p "$dist"
dist=$(cd "$dist" && pwd)
work=$(mktemp -d /tmp/stonetread.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
export UV_NO_CONFIG=1

# CPython from the manylinux image, or uv-managed interpreters on the host.
interpreter() {
    local request=$1
    if [[ -d /opt/python/cp314-cp314 ]]; then
        local cp=cp${request/./}
        echo "/opt/python/${cp%t}-$cp/bin/python"
    else
        uv python find --no-project --managed-python "$request"
    fi
}

if [[ $stage == test ]]; then
    version=$("$(interpreter 3.14)" -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["workspace"]["package"]["version"])')
    for request in 3.14 3.14t 3.15 3.15t; do
        envdir="$work/$request"
        uv venv --python "$(interpreter "$request")" "$envdir"
        uv pip install --python "$envdir/bin/python" --no-index --only-binary :all: --no-deps \
            --find-links "$dist" "stonetread==$version"
        "$envdir/bin/python" -I scripts/release/smoke.py "$request" "$version"
    done
    exit 0
fi

# The backend runs in build isolation, outside the uv-managed dev environment.
uv export --project crates/stonetread-py --locked --only-group dev --no-hashes --no-annotate \
    --python "$(interpreter 3.14)" | grep '^maturin==' > "$work/constraints.txt"
build=(uv build --no-sources --build-constraints "$work/constraints.txt" --out-dir "$work/out")

case "$stage" in
    sdist)
        python=$(interpreter 3.14)
        "$python" scripts/release/notices.py
        "${build[@]}" --python "$python" --sdist crates/stonetread-py
        cp "$work"/out/*.tar.gz "$dist/"
        ;;
    wheels)
        sources=("$dist"/stonetread-*.tar.gz)
        if [[ ${#sources[@]} != 1 || ! -f ${sources[0]} ]]; then
            echo "Expected exactly one sdist in $dist" >&2
            exit 1
        fi
        # uv may unpack outside the checkout where rust-toolchain.toml has no effect.
        if command -v rustup >/dev/null; then
            RUSTUP_TOOLCHAIN=$(rustup show active-toolchain | cut -d' ' -f1)
            export RUSTUP_TOOLCHAIN
        fi
        if [[ $(uname -s) == Linux ]]; then
            export MATURIN_PEP517_ARGS="--compatibility manylinux_2_28"
        fi
        export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$work/target"}
        export RUSTFLAGS="--remap-path-prefix=$HOME=/rust --remap-path-prefix=/tmp=/build --remap-path-prefix=/private/tmp=/build"
        export CFLAGS="-ffile-prefix-map=$HOME=/rust" CXXFLAGS="-ffile-prefix-map=$HOME=/rust"
        for request in 3.14 3.14t 3.15; do
            "${build[@]}" --python "$(interpreter "$request")" --wheel "${sources[0]}"
        done
        cp "$work"/out/*.whl "$dist/"
        ;;
    *) echo "Use sdist, wheels or test" >&2; exit 2 ;;
esac
