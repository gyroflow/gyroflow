#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Prepares Qt >= 6.8 for iOS for the Gyroflow build:
#  1. Since Qt 6.8 the iOS modules are static frameworks (lib/QtCore.framework/QtCore), while
#     build.rs and qttypes look for include/QtCore/... and lib/libQt6Core.a. Add symlinks with
#     the classic layout.
#  2. Rebuilds the Qt iOS platform plugin (libqios.a) with the patches in _deployment/ios/qt-patches.
#     Qt sizes the screen from UIScreen.bounds, but with the UIScene life cycle a scene can be shown on a
#     display UIScreen doesn't report (the inner display of iPhone Duo), so the app rendered at the size of
#     the outer display and the inner one stayed black.
#
# Usage: ios_qt_patch.sh <Qt version> <ext dir>
# Idempotent: the original plugin is kept as libqios.a.orig.
set -euo pipefail

VER="$1"
EXT="$2"
PATCHES="$(cd "$(dirname "${BASH_SOURCE[0]}")/../_deployment/ios/qt-patches" && pwd)"
QT_IOS="$EXT/$VER/ios"
QT_HOST="$EXT/$VER/macos"
SRC="$EXT/qt-src/qtbase-everywhere-src-$VER"
BUILD="$EXT/qt-src/build-ios-$VER"

# ---------------------------------------- 1. Classic layout ----------------------------------------
for fw in "$QT_IOS"/lib/Qt*.framework; do
    name="$(basename "$fw" .framework)" # QtCore
    mod="${name#Qt}"                    # Core
    [[ "$mod" =~ ^(.*Test.*|Designer.*|UiTools|UiPlugin|Linguist.*|QDoc.*)$ ]] && continue
    [ -f "$fw/$name" ] || continue
    [ -e "$QT_IOS/include/$name" ] || ln -s "../lib/$name.framework/Headers" "$QT_IOS/include/$name"
    [ -e "$QT_IOS/lib/libQt6$mod.a" ] || ln -s "$name.framework/$name" "$QT_IOS/lib/libQt6$mod.a"
done

# ---------------------------------------- 2. Patched libqios.a ----------------------------------------
DEST="$QT_IOS/plugins/platforms/libqios.a"
if [ -f "$DEST.orig" ]; then
    echo "libqios.a is already patched"
    exit 0
fi

mkdir -p "$EXT/qt-src"
if [ ! -d "$SRC" ]; then
    curl -fL "https://download.qt.io/official_releases/qt/${VER%.*}/$VER/submodules/qtbase-everywhere-src-$VER.tar.xz" -o "$EXT/qt-src/qtbase.tar.xz"
    tar -xf "$EXT/qt-src/qtbase.tar.xz" -C "$EXT/qt-src"
    rm "$EXT/qt-src/qtbase.tar.xz"
    for p in "$PATCHES"/*.patch; do
        patch -d "$SRC" -p1 < "$p"
    done
fi

if [ ! -f "$BUILD/build.ninja" ]; then
    mkdir -p "$BUILD"
    (cd "$BUILD" && "$SRC/configure" -release -nomake examples -nomake tests -platform macx-ios-clang -- -DQT_HOST_PATH="$QT_HOST" -DCMAKE_OSX_ARCHITECTURES=arm64 -DQT_BUILD_TESTS=OFF)
fi
cmake --build "$BUILD" --target QIOSIntegrationPlugin --parallel

LIB="$(find "$BUILD" -name libqios.a -path '*platforms*' | head -1)"
cp "$DEST" "$DEST.orig"
cp "$LIB" "$DEST"
echo "Installed the patched $DEST"
