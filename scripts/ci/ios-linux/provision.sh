#!/usr/bin/env bash
# Copyright © The Daybrite Project
# SPDX-License-Identifier: MPL-2.0
#
# What an Ubuntu runner needs to build, run and test ios-uikit apps through x86Sim
# (.github/workflows/ios-linux.yml, DESIGN.md §20). One step per argument:
#
#     provision.sh keys                  cache keys and paths, for $GITHUB_OUTPUT
#     provision.sh xcode-parts OUT       (macOS) the parts of Xcode a Linux build uses, as OUT
#     provision.sh host [apt-package…]   packages, user namespaces and x86Sim itself
#     provision.sh dev PARTS             Swift, the iOS SDK and Swift Build, from PARTS
#     provision.sh runtime               Apple's iOS runtime, cut down
#     provision.sh devices               the devices the tests use, each booted once
#     provision.sh translate             the runtime's most used code, translated for this CPU
#     provision.sh shaders               the cache key of Mesa's compiled shaders, for $GITHUB_OUTPUT
#     provision.sh cargo-env             the iOS cross-compile environment, for $GITHUB_ENV
#
# `host` runs in every job, and `translate` in those that boot a device. The other steps run when
# their cache is missing: `dev`, `runtime` and `devices` take 10 to 20 minutes each, and restoring
# what one made takes 90 seconds at most.
#
# Apple's SDK and runtime go into this repository's Actions cache only. They are not ours to
# publish, so never upload either as an artifact or a release asset.

set -euo pipefail

X86SIM_VERSION=0.18.0
X86SIM_SHA256=64bc07a8d1a887876b0814e8fee9350ed1f80aa4d06b5284c179dc64f74247bc
XCODE_BUILD=27C47     # Xcode 27.3
RUNTIME_BUILD=24B8117 # iOS 27.2
# The models day's CI drives on a Mac (`iPhone * Pro Max`, `iPad Pro 13-inch`), under their own
# names, so `day devices boot --device` finds them by the same patterns.
DEVICES=("iPhone 18 Pro Max" "iPad Pro 13-inch (M5)")
# Raise to make a cache again after changing its step: the devices', and all the others.
DEVICES_REVISION=2
REVISION=1

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
data="$HOME/.local/share/x86sim"
# SwiftPM keeps its SDKs here because hosted runners set XDG_CONFIG_HOME.
sdk="$HOME/.config/swiftpm/swift-sdks/darwin.artifactbundle"

die() {
  echo "::error::$*"
  exit 1
}

step() {
  local start=$SECONDS
  echo "::group::$*"
  "$@"
  echo "::endgroup::"
  echo "$((SECONDS - start)) s: $*"
}

keys() {
  local trim
  trim="$(sha256sum "$here/trim-runtime.py" | cut -c1-12)"
  cat <<KEYS
xcode-key=ios-linux-xcode-$XCODE_BUILD-r$REVISION
dev-key=ios-linux-dev-$X86SIM_VERSION-$XCODE_BUILD-r$REVISION
parts-key=ios-linux-parts-$X86SIM_VERSION-$XCODE_BUILD-r$REVISION
runtime-key=ios-linux-runtime-$RUNTIME_BUILD-$trim-r$REVISION
devices-key=ios-linux-devices-$X86SIM_VERSION-$RUNTIME_BUILD-$trim-r$DEVICES_REVISION
dev-path<<END
~/.local/share/x86sim-dev
~/.local/share/omarchy-apple-dev/swiftbuild
~/.local/lib/omarchy-apple-dev
~/.local/bin/xtool
~/.local/bin/rcodesign
~/.config/omarchy-apple-dev
~/.config/swiftpm/swift-sdks
~/.cache/omarchy-apple-dev/actool-build
~/.cache/xtool
END
parts-path<<END
~/.local/share/x86sim/applesim
~/.local/share/x86sim/xcrt
END
runtime-path=~/.local/share/x86sim/runtimes
devices-path<<END
~/.cache/x86sim/jc-$RUNTIME_BUILD
~/.local/share/x86sim/var
END
KEYS
}

# Xcode.app is 5 GB and most of it is macOS programs. These parts are what `x86sim dev setup`
# reads: the SDKs and Swift libraries, the simulator's helper programs, and the package that
# holds Apple's SimulatorHID and CoreSimulatorBridge.
xcode_parts() {
  local out="$1" app="" candidate
  for candidate in /Applications/Xcode*.app; do
    if [ "$(plutil -extract ProductBuildVersion raw "$candidate/Contents/version.plist")" = "$XCODE_BUILD" ]; then
      app="$(cd "$candidate" && pwd -P)"
    fi
  done
  [ -n "$app" ] || die "no Xcode $XCODE_BUILD on this image: $(echo /Applications/Xcode*.app)"

  local name parts=() platform part
  name="$(basename "$app")"
  parts=(Info.plist version.plist Resources/Packages/XcodeSystemResources.pkg
    Frameworks/SiriSSUKitModel.framework Developer/usr/bin/xcresulttool)
  for part in swift swift_static clang; do
    parts+=("Developer/Toolchains/XcodeDefault.xctoolchain/usr/lib/$part")
  done
  # x86Sim's setup wants a test agent of every simulator platform; `dev` drops the three that
  # are not iOS once it has them.
  for platform in MacOSX iPhoneOS iPhoneSimulator AppleTVSimulator WatchSimulator XRSimulator; do
    for part in Info.plist Developer/SDKs Developer/Library/Frameworks Developer/Library/PrivateFrameworks \
      Developer/Library/Xcode/Agents Developer/usr/lib "Library/Application Support"; do
      part="Developer/Platforms/$platform.platform/$part"
      if [ -e "$app/Contents/$part" ]; then parts+=("$part"); fi
    done
  done
  COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata --exclude prebuilt-modules \
    -C "$(dirname "$app")" -cf - "${parts[@]/#/$name/Contents/}" | zstd -T0 -10 -q -o "$out"
  ls -lh "$out"
}

host() {
  # Ubuntu blocks unprivileged user namespaces, which x86Sim runs its simulators in.
  sudo sysctl -q -w kernel.apparmor_restrict_unprivileged_userns=0
  # Vulkan on the CPU for the screen, and the converters x86Sim's `actool` runs on images.
  "$here/../apt-install.sh" --no-install-recommends \
    mesa-vulkan-drivers librsvg2-bin poppler-utils libheif-examples "$@"

  local app="$HOME/.local/opt/x86sim-$X86SIM_VERSION"
  mkdir -p "$HOME/.local/bin" "$HOME/.local/opt"
  local image="$HOME/.local/opt/x86sim.AppImage"
  curl -fsSL --retry 3 -o "$image" \
    "https://github.com/x86sim/x86sim/releases/download/v$X86SIM_VERSION/x86sim-$X86SIM_VERSION-x86_64.AppImage"
  echo "$X86SIM_SHA256  $image" | sha256sum -c -
  chmod +x "$image"
  # Unpacked, because a hosted runner has no FUSE to mount it with.
  (cd "$HOME/.local/opt" && "$image" --appimage-extract >/dev/null && mv squashfs-root "$app")
  rm "$image"
  printf '#!/bin/sh\nexec "%s/AppRun" x86sim "$@"\n' "$app" >"$HOME/.local/bin/x86sim"
  chmod +x "$HOME/.local/bin/x86sim"
  if [ -n "${GITHUB_PATH:-}" ]; then echo "$HOME/.local/bin" >>"$GITHUB_PATH"; fi
  # Pre-translation is the `translate` step's, never in the background of a test: an installed
  # app would queue one that rewrites the whole image, and a debug build of an app this size does
  # not fit in it anyway. That step also leaves a load average behind that a boot would otherwise
  # wait out.
  if [ -n "${GITHUB_ENV:-}" ]; then
    printf '%s\n' X86SIM_NO_AUTO_AOT=1 X86SIM_APP_AOT=0 X86SIM_MAX_LOAD=0 \
      MESA_SHADER_CACHE_DIR="$HOME/.cache/ios-linux-shaders" >>"$GITHUB_ENV"
  fi
  "$HOME/.local/bin/x86sim" version
}

dev() {
  local archive="$1" source="$HOME/xcode-apple-sdk-src" platform
  mkdir -p "$source"
  zstd -dc "$archive" | tar -C "$source" -xf -
  mv "$source"/Xcode*.app "$source/Xcode.app.tmp"
  mv "$source/Xcode.app.tmp" "$source/Xcode.app"
  step x86sim dev setup swift
  step x86sim dev setup toolchain
  step x86sim dev setup swiftbuild
  for platform in AppleTVSimulator WatchSimulator XRSimulator; do
    rm -rf "$sdk/Developer/Platforms/$platform.platform"
  done
  rm -rf "$source"
  # Of the setup's own work folders, a build reads `actool` and the SDK's version stamp.
  local work="$HOME/.cache/omarchy-apple-dev"
  cp -L "$work/actool-build/release/actool" "$HOME/actool"
  rm -rf "$work" "$HOME/.cache/xtool"/*.xtoolsdk
  mkdir -p "$work/actool-build/release"
  mv "$HOME/actool" "$work/actool-build/release/actool"
  du -shc "$work" "$HOME/.cache/xtool" "$HOME/.local/share/x86sim-dev"/* "$sdk" "$HOME/.local/share/omarchy-apple-dev"/* \
    "$HOME/.local/lib/omarchy-apple-dev" "$data/applesim" "$data/xcrt"
}

runtime() {
  step x86sim runtime fetch "$RUNTIME_BUILD"
  step python3 -I "$here/trim-runtime.py" "$(echo "$data"/runtimes/*-"$RUNTIME_BUILD"-arm64)"
}

# Translate the runtime's most used code ahead of time. The result only fits this CPU model, and
# hosted runners have several, so each job makes its own (40 s) from the cached profiles.
translate() {
  step x86sim aot --jc "$HOME/.cache/x86sim/jc-$RUNTIME_BUILD" update
}

# The key prefix of the shaders Mesa has compiled, for $GITHUB_OUTPUT. They are machine code for
# this CPU, and a job without them stands still for seconds wherever a page draws something new.
shaders() {
  local cpu
  cpu="$({
    grep -m1 '^model name' /proc/cpuinfo
    grep -m1 '^flags' /proc/cpuinfo
    dpkg-query -W mesa-vulkan-drivers
  } | sha256sum | cut -c1-12)"
  echo "key=ios-linux-shaders-$X86SIM_VERSION-$RUNTIME_BUILD-$cpu-r$REVISION"
}

devices() {
  local device profiles="$HOME/.cache/x86sim/jc-$RUNTIME_BUILD"
  translate
  for device in "${DEVICES[@]}"; do
    step x86sim device create --model "$device" "$device"
    # These runners draw on the CPU, so a 3x phone is drawn at 2x. `fast` also turns motion and
    # transparency down. Those stay on, so transitions and blurs are the ones a Mac draws.
    step x86sim fidelity "$device" fast
    step x86sim --phone "$device" ui reduce_motion disabled
    step x86sim --phone "$device" ui reduce_transparency disabled
    step x86sim start "$device" --wait 120
    step x86sim --phone "$device" wait home 900
    step x86sim stop "$device"
  done
  x86sim check || true
  # Keep what the programs ran, for `translate`, and not the translation.
  rm -rf "$profiles"/*.aot "$profiles"/*.aot.* "$profiles"/aot/{chunks,hot.bin,manifest.json,progress.json}
  du -shc "$profiles" "$data/var"/*
}

# What Xcode hands a build script on a Mac, for a cargo that runs outside `day build`.
cargo_env() {
  local dev="$HOME/.local/share/x86sim-dev" root cc target key arch
  local swift="$dev/swift/usr/bin"
  # Build scripts also run `xcrun` by name.
  if [ -n "${GITHUB_PATH:-}" ]; then printf '%s\n' "$dev/bin" "$dev/shims/rust" >>"$GITHUB_PATH"; fi
  while read -r target sdk_name arch; do
    root="$("$dev/bin/xcrun" --sdk "$sdk_name" --show-sdk-path)"
    cc="$dev/shims/rust/$target-cc"
    [ -x "$cc" ] || die "x86Sim's toolchain has no $cc"
    key="${target//-/_}"
    cat <<ENV
CARGO_TARGET_$(tr '[:lower:]' '[:upper:]' <<<"$key")_LINKER=$cc
CC_$key=$cc
CXX_$key=$cc
AR_$key=$swift/llvm-ar
CFLAGS_$key=-isysroot $root
CXXFLAGS_$key=-isysroot $root
BINDGEN_EXTRA_CLANG_ARGS_$key=--target=$arch -isysroot $root
ENV
  done <<'TARGETS'
aarch64-apple-ios-sim iphonesimulator arm64-apple-ios-simulator
aarch64-apple-ios iphoneos arm64-apple-ios
TARGETS
}

command="${1:?usage: provision.sh <keys|xcode-parts|host|dev|runtime|devices|translate|shaders|cargo-env> […]}"
shift
case "$command" in
  keys | host | dev | runtime | devices | translate | shaders) "$command" "$@" ;;
  xcode-parts) xcode_parts "$@" ;;
  cargo-env) cargo_env ;;
  *) die "provision.sh: no step named $command" ;;
esac
