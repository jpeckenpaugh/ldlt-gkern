#!/usr/bin/env bash
# Build and smoke-test the ldlt-gkern Docker image.
#
# Usage:
#   scripts/ci/container-smoke.sh [--image NAME] [--no-build] [--full]
#
# Default: build the image (unless --no-build) and run a fast in-container
# toolchain/provenance/pytest-availability check.
# --full: additionally run the image's default command (`uv run pytest -v`),
# which compiles the component Rust crates and runs the full test suite.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
IMAGE="ldlt-gkern:ci"
DO_BUILD=1
RUN_FULL=0

while [ "$#" -gt 0 ]; do
    case "$1" in
        --image)
            [ "$#" -ge 2 ] || { echo "--image requires a value" >&2; exit 2; }
            IMAGE="$2"
            shift 2
            ;;
        --no-build)
            DO_BUILD=0
            shift
            ;;
        --full)
            RUN_FULL=1
            shift
            ;;
        -h|--help)
            sed -n '2,12p' "$0"
            exit 0
            ;;
        *)
            echo "unknown argument: $1" >&2
            exit 2
            ;;
    esac
done

if ! command -v docker >/dev/null 2>&1; then
    echo "docker CLI not found" >&2
    exit 127
fi

if [ "$DO_BUILD" -eq 1 ]; then
    echo "==> docker build -t ${IMAGE} ${ROOT}"
    docker build -t "${IMAGE}" "${ROOT}"
fi

echo "==> smoke-checking ${IMAGE}"
docker run --rm "${IMAGE}" bash -euo pipefail -c '
python3 --version
uv --version
uv run python -c "import sys; assert sys.version_info[:2] == (3, 13), sys.version; print(sys.version)"
node --version
rustc --version
cargo --version
git --version
test -f grounded-kernel/pyproject.toml
test -f grounded-kernel/src/grounded_kernel/__init__.py
git -C grounded-kernel rev-parse --verify HEAD
test -z "$(git -C grounded-kernel status --porcelain)"
uv run pytest --version
echo "container smoke OK"
'

if [ "$RUN_FULL" -eq 1 ]; then
    echo "==> running full test suite via image CMD"
    docker run --rm "${IMAGE}"
fi

echo "==> container smoke passed (${IMAGE})"
