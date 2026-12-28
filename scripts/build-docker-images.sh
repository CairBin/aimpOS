#!/usr/bin/env bash
# Build offline multi-arch Docker image bundles for AIMP:
#   - linux/amd64  (Synology NAS x86_64 / Linux servers)
#   - linux/arm64  (Raspberry Pi 4/5 64-bit / ARM64 NAS)
#
# Usage:
#   ./scripts/build-docker-images.sh                # Build BOTH amd64 and arm64
#   ./scripts/build-docker-images.sh amd64          # Build only amd64 (Synology x86_64)
#   ./scripts/build-docker-images.sh arm64          # Build only arm64 (Raspberry Pi)
#
# Optional env vars:
#   IMAGE_NAME=ghcr.io/cairbin/aimpos
#   IMAGE_TAG=latest
#   OUT_DIR=target/docker-images
#   CARGO_BUILD_JOBS=4
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IMAGE_NAME="${IMAGE_NAME:-ghcr.io/cairbin/aimpos}"
IMAGE_TAG="${IMAGE_TAG:-latest}"
OUT_DIR="${OUT_DIR:-${ROOT_DIR}/target/docker-images}"
BUILDER_NAME="${BUILDER_NAME:-aimp-multiarch}"

if [[ -z "${CARGO_BUILD_JOBS:-}" ]]; then
  if command -v nproc >/dev/null 2>&1; then
    CORES="$(nproc)"
  elif command -v sysctl >/dev/null 2>&1; then
    CORES="$(sysctl -n hw.ncpu 2>/dev/null || echo 2)"
  else
    CORES=2
  fi
  if (( CORES > 4 )); then
    CARGO_BUILD_JOBS=4
  else
    CARGO_BUILD_JOBS="${CORES}"
  fi
fi

if [[ $# -eq 0 ]]; then
  ARCHES=("amd64" "arm64")
else
  ARCHES=("$@")
fi

if ! command -v docker >/dev/null 2>&1; then
  echo "[ERROR] docker is not installed or not in PATH." >&2
  exit 1
fi

if ! docker buildx version >/dev/null 2>&1; then
  echo "[ERROR] docker buildx plugin is required (install docker-buildx-plugin or Docker Desktop)." >&2
  exit 1
fi

HOST_ARCH="$(uname -m)"
NEED_QEMU=0
for a in "${ARCHES[@]}"; do
  case "${a}" in
    amd64)
      [[ "${HOST_ARCH}" != "x86_64" && "${HOST_ARCH}" != "amd64" ]] && NEED_QEMU=1
      ;;
    arm64)
      [[ "${HOST_ARCH}" != "aarch64" && "${HOST_ARCH}" != "arm64" ]] && NEED_QEMU=1
      ;;
    *)
      echo "[ERROR] Unsupported arch '${a}'. Use: amd64 | arm64" >&2
      exit 1
      ;;
  esac
done

# Register QEMU binfmt emulators on Linux when cross-building
if [[ "${NEED_QEMU}" -eq 1 && "$(uname -s)" == "Linux" ]]; then
  echo "==> Registering QEMU binfmt handlers for cross-architecture build..."
  docker run --privileged --rm tonistiigi/binfmt --install arm64,amd64 >/dev/null
fi

# Ensure a docker-container buildx builder exists (supports cross-arch & type=docker output)
if ! docker buildx inspect "${BUILDER_NAME}" >/dev/null 2>&1; then
  echo "==> Creating buildx builder '${BUILDER_NAME}'..."
  docker buildx create --name "${BUILDER_NAME}" --driver docker-container --bootstrap >/dev/null
fi

mkdir -p "${OUT_DIR}"

echo "==> Building AIMP Docker bundles (tag: ${IMAGE_NAME}:${IMAGE_TAG}, jobs: ${CARGO_BUILD_JOBS})"
for a in "${ARCHES[@]}"; do
  PLATFORM="linux/${a}"
  TAR_PATH="${OUT_DIR}/aimp-linux-${a}.tar"
  GZ_PATH="${OUT_DIR}/aimp-linux-${a}.tar.gz"
  echo ""
  echo "==> [${PLATFORM}] Building image -> ${GZ_PATH}"
  docker buildx build \
    --builder "${BUILDER_NAME}" \
    --platform "${PLATFORM}" \
    --build-arg "CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}" \
    --tag "${IMAGE_NAME}:${IMAGE_TAG}" \
    --output "type=docker,dest=${TAR_PATH}" \
    "${ROOT_DIR}"

  echo "==> [${PLATFORM}] Compressing with gzip..."
  gzip -9 -f "${TAR_PATH}"
done

(
  cd "${OUT_DIR}"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum aimp-linux-*.tar.gz > SHA256SUMS.txt
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 aimp-linux-*.tar.gz > SHA256SUMS.txt
  fi
)

echo ""
echo "==> Done! Output files in ${OUT_DIR}:"
ls -lh "${OUT_DIR}"/aimp-linux-*.tar.gz "${OUT_DIR}/SHA256SUMS.txt" 2>/dev/null || true
echo ""
echo "Next steps:"
echo "  [Synology NAS x86_64] Container Manager -> Image -> Action -> Import -> aimp-linux-amd64.tar.gz"
echo "  [Raspberry Pi 64-bit] docker load -i aimp-linux-arm64.tar.gz"
