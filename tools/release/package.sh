#!/bin/sh
# Makes a ready-made `rain` for this computer's system, LLVM inside:
#
#     tools/release/package.sh VERSION OUT
#
# writes OUT/rain-VERSION-SYSTEM.tar.gz and its .sha256. It runs on macOS and
# Linux, for the version of the system it's made on and later ones, so
# releases are made on the oldest one supported (.github/workflows/release.yml).
set -eu
version=$1
mkdir -p "$2"
out=$(cd "$2" && pwd)
cd "$(dirname "$0")/../.."

case "$(uname -s)" in
Darwin)
  system=macos
  llvm=${LLVM_SYS_221_PREFIX:-$(brew --prefix llvm@22)}
  zstd=$(brew --prefix zstd)
  llvm_license=${LLVM_LICENSE:-$llvm/LICENSE.TXT}
  zstd_license=${ZSTD_LICENSE:-$zstd/LICENSE}
  libraries=$zstd/lib/libzstd.a
  others=
  ;;
Linux)
  system=linux
  llvm=${LLVM_SYS_221_PREFIX:-/usr/lib/llvm-22}
  llvm_license=${LLVM_LICENSE:-/usr/share/doc/llvm-22-dev/copyright}
  zstd_license=${ZSTD_LICENSE:-/usr/share/doc/libzstd-dev/copyright}
  # Debian's LLVM uses libffi, whose version differs between releases.
  libraries=$(ls /usr/lib/*-linux-gnu/libzstd.a /usr/lib/*-linux-gnu/libffi.a)
  others=${FFI_LICENSE:-/usr/share/doc/libffi-dev/copyright}
  ;;
*)
  echo "package.sh: only macOS and Linux" >&2
  exit 1
  ;;
esac
case "$(uname -m)" in
arm64 | aarch64) machine=arm64 ;;
x86_64) machine=x86_64 ;;
*) echo "package.sh: unknown machine $(uname -m)" >&2; exit 1 ;;
esac
name=rain-$version-$system-$machine

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# Only static libraries in this folder, so the linker can't pick the shared
# ones, which the computer that runs `rain` may not have.
mkdir -p "$work/lib" "$work/$name"
cp $libraries "$work/lib/"
export LLVM_SYS_221_PREFIX="$llvm"
LIBRARY_PATH="$work/lib" RUSTFLAGS="${RUSTFLAGS:-} -L native=$work/lib" \
  cargo build --release --locked -p rain_driver --no-default-features --features bundled-llvm

cp "${CARGO_TARGET_DIR:-target}/release/rain" "$work/$name/rain"
strip -x "$work/$name/rain" 2>/dev/null || strip "$work/$name/rain"
if [ "$system" = macos ]; then
  codesign -f -s "${CODESIGN_IDENTITY:--}" "$work/$name/rain" 2>/dev/null
  needs=$(otool -L "$work/$name/rain" | tail -n +2 | grep -v -e '/usr/lib/' -e '/System/Library/' || true)
else
  # Beside C's and C++'s own libraries, only zlib, which every system has.
  needs=$(ldd "$work/$name/rain" | grep -v -E 'linux-vdso|ld-linux|lib(c|m|dl|rt|pthread|gcc_s|stdc\+\+|z)\.so' || true)
fi
if [ -n "$needs" ]; then
  echo "package.sh: rain needs libraries another computer may not have:" >&2
  echo "$needs" >&2
  exit 1
fi
cp LICENSE NOTICE "$work/$name/"
python3 -I tools/release/notices.py "$llvm_license" "$zstd_license" $others >"$work/$name/THIRD-PARTY.txt"
"$work/$name/rain" --version
COPYFILE_DISABLE=1 tar --no-xattrs -czf "$out/$name.tar.gz" -C "$work" "$name"
cd "$out"
if command -v sha256sum >/dev/null; then sha256sum "$name.tar.gz"; else shasum -a 256 "$name.tar.gz"; fi | tee "$name.tar.gz.sha256"
