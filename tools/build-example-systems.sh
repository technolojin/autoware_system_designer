#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
AWSD_MANIFEST="${REPO_ROOT}/autoware_system_designer/rust/Cargo.toml"
DEPLOYMENT_FILE="${REPO_ROOT}/demo/autoware_system_designer_demo_systems/deployment/type_alpha.deployments.yaml"

# awsd of this checkout, built by cargo when it is out of date. AWSD names a binary to run instead.
awsd() {
  if [[ -n "${AWSD:-}" ]]; then
    "${AWSD}" "$@"
  else
    cargo run --quiet --release --locked --manifest-path "${AWSD_MANIFEST}" --package awsd-cli -- "$@"
  fi
}

if [[ -z "${AWSD:-}" ]] && ! command -v cargo > /dev/null; then
  echo "[build-system-design-examples] cargo not found: install Rust, or set AWSD to an awsd binary"
  exit 1
fi

if [[ ! -f "${DEPLOYMENT_FILE}" ]]; then
  echo "[build-system-design-examples] Missing deployment file: ${DEPLOYMENT_FILE}"
  exit 1
fi

TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/autoware-system-design-examples.XXXXXX")"
MANIFEST_DIR="${TMP_ROOT}/manifest"
OUTPUT_DIR="${TMP_ROOT}/output"
TEMP_INSTALL_PREFIX="${TMP_ROOT}/install"
LOG_FILE="${TMP_ROOT}/deployment.log"

cleanup() {
  rm -rf -- "${TMP_ROOT}"
}
trap cleanup EXIT INT TERM

mkdir -p "${MANIFEST_DIR}" "${OUTPUT_DIR}" "${TEMP_INSTALL_PREFIX}"

echo "[build-system-design-examples] Collecting manifests (source mode, no build required)..."
awsd collect \
  "${REPO_ROOT}" \
  "${MANIFEST_DIR}" \
  "${TEMP_INSTALL_PREFIX}" \
  --package-map-mode source

echo "[build-system-design-examples] Running awsd deploy..."
awsd deploy \
  --log-file "${LOG_FILE}" \
  --strict on \
  --print-level ERROR \
  --print-stdout \
  "${DEPLOYMENT_FILE}" \
  "${MANIFEST_DIR}" \
  "${OUTPUT_DIR}"

echo "[build-system-design-examples] Deploy generation completed successfully. Log: ${LOG_FILE}"
