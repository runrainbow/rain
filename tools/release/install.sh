#!/bin/sh
# Installs Rain (https://runrain.dev) on macOS or Linux:
#
#     curl -fsSL https://runrain.dev/install.sh | sh
#
# It puts `rain` in ~/.rain/bin and adds that folder to your shell's PATH.
# Nothing needs sudo, and nothing outside your home folder changes. To take
# it out again, delete ~/.rain and the line it says it added.
#
# RAIN_INSTALL   another folder than ~/.rain
# RAIN_NO_PATH=1 leave the shell's settings alone
# RAIN_DOWNLOAD  another place to download from (for testing)
set -eu

# Everything is in a function, so a download cut short runs nothing.
main() {
  version="@VERSION@"
  from=${RAIN_DOWNLOAD:-https://github.com/runrainbow/rain/releases/download/v$version}
  home=${RAIN_INSTALL:-$HOME/.rain}

  case "$(uname -s)" in
  Darwin) system=macos ;;
  Linux) system=linux ;;
  *) stop "Rain runs on macOS and Linux. On Windows, use WSL." ;;
  esac
  case "$(uname -m)" in
  arm64 | aarch64) machine=arm64 ;;
  x86_64 | amd64) machine=x86_64 ;;
  *) stop "there's no download for $(uname -m); build Rain from source: https://github.com/runrainbow/rain" ;;
  esac

  # A checksum per system, written here when the release was made, so a
  # changed download is refused.
  case "$system-$machine" in
  macos-arm64) sum="@SUM_MACOS_ARM64@" ;;
  linux-arm64) sum="@SUM_LINUX_ARM64@" ;;
  linux-x86_64) sum="@SUM_LINUX_X86_64@" ;;
  *) sum= ;;
  esac
  case "$sum" in
  "" | @*) stop "there's no download for $system on $machine yet; build Rain from source: https://github.com/runrainbow/rain" ;;
  esac

  work=$(mktemp -d)
  trap 'rm -rf "$work"' EXIT
  name=rain-$version-$system-$machine
  say "Downloading Rain $version ..."
  curl -fsSL "$from/$name.tar.gz" -o "$work/rain.tar.gz" || stop "couldn't download $from/$name.tar.gz"
  if command -v sha256sum >/dev/null; then
    got=$(sha256sum "$work/rain.tar.gz" | cut -d' ' -f1)
  else
    got=$(shasum -a 256 "$work/rain.tar.gz" | cut -d' ' -f1)
  fi
  [ "$got" = "$sum" ] || stop "the download isn't the file that was released (its checksum is $got), so nothing was installed"
  tar -xzf "$work/rain.tar.gz" -C "$work"
  "$work/$name/rain" --version >/dev/null || stop "this download doesn't run here; build Rain from source: https://github.com/runrainbow/rain"

  mkdir -p "$home/bin"
  # Moved into place, so a running `rain` keeps its own file.
  mv "$work/$name/rain" "$home/bin/rain.new"
  mv "$home/bin/rain.new" "$home/bin/rain"
  for f in LICENSE NOTICE THIRD-PARTY.txt; do cp "$work/$name/$f" "$home/$f"; done
  say "Installed $("$home/bin/rain" --version) in $home/bin"

  add_path "$home/bin"
  needs
  say ""
  say "Try it:  rain new hello && cd hello && rain run"
}

say() { printf '%s\n' "$1"; }

stop() {
  printf 'install.sh: %s\n' "$1" >&2
  exit 1
}

# Adds $1 to PATH in the shell's settings, once, and says so.
add_path() {
  case ":$PATH:" in *":$1:"*) return 0 ;; esac
  line="export PATH=\"$1:\$PATH\""
  case "$(basename "${SHELL:-sh}")" in
  zsh) file=${ZDOTDIR:-$HOME}/.zshrc ;;
  bash) if [ "$(uname -s)" = Darwin ]; then file=$HOME/.bash_profile; else file=$HOME/.bashrc; fi ;;
  fish)
    file=${XDG_CONFIG_HOME:-$HOME/.config}/fish/config.fish
    line="fish_add_path \"$1\""
    ;;
  *) file=$HOME/.profile ;;
  esac
  if [ -n "${RAIN_NO_PATH:-}" ]; then
    say "Add it to your PATH:  $line"
    return 0
  fi
  mkdir -p "$(dirname "$file")"
  if ! grep -qsF "$line" "$file"; then
    printf '\n%s\n' "$line" >>"$file"
    say "Added to $file:  $line"
  fi
  say "Open a new terminal, or run this in the one you have:  $line"
}

# What Rain needs beside it, when it isn't there.
needs() {
  if [ "$(uname -s)" = Darwin ]; then
    xcode-select -p >/dev/null 2>&1 || say "Rain links programs with Apple's command-line tools. Install them:  xcode-select --install"
    [ -e /opt/homebrew/opt/openssl@3/lib ] || [ -e /usr/local/opt/openssl@3/lib ] ||
      say "Web programs (http, tls, crypto) need OpenSSL:  brew install openssl@3"
  else
    command -v cc >/dev/null || command -v clang >/dev/null ||
      say "Rain links programs with a C compiler. On Debian and Ubuntu:  sudo apt install clang"
    [ -e /usr/include/openssl/ssl.h ] || say "Web programs (http, tls, crypto) need OpenSSL. On Debian and Ubuntu:  sudo apt install libssl-dev"
  fi
}

main "$@"
