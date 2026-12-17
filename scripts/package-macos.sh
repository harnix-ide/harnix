#!/usr/bin/env bash
# 在仓库根目录运行，使用刚编译好的两个 release 程序。
set -euo pipefail

arch=$(uname -m)
version=$(cargo metadata --locked --no-deps --format-version 1 | python3 -c '
import json, sys
print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "harnix-desktop"))
')
# 用短路径，避免握手测试的 Unix socket 路径超长。
work=$(mktemp -d /tmp/harnix.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
app="$work/Harnix.app"
bin="$app/Contents/MacOS"
resources="$app/Contents/Resources"
icons="$work/Harnix.iconset"
mkdir -p "$bin" "$resources" "$icons"
cp target/release/harnix target/release/harnixd "$bin/"
cp LICENSE NOTICE "$resources/"
for name in harnix harnixd; do
    lipo "$bin/$name" -verify_arch "$arch"
done

icon=crates/harnix-desktop/assets/harnix-icon.png
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$icon" --out "$icons/icon_${size}x${size}.png" >/dev/null
    sips -z "$((size * 2))" "$((size * 2))" "$icon" --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$resources/Harnix.icns"

cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Harnix</string>
    <key>CFBundleIdentifier</key><string>com.github.harnix-ide.harnix</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleExecutable</key><string>harnix</string>
    <key>CFBundleIconFile</key><string>Harnix.icns</string>
    <key>CFBundleShortVersionString</key><string>${version%%-*}</string>
    <key>CFBundleVersion</key><string>${GITHUB_RUN_NUMBER:-1}</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF
plutil -lint "$app/Contents/Info.plist"
# 只做本地临时签名。先签内嵌服务端，再签整个应用。
codesign --force --sign - "$bin/harnixd"
codesign --force --sign - "$app"
zip="target/Harnix-macos-$arch.zip"
ditto -c -k --norsrc --keepParent "$app" "$zip"
ditto -x -k "$zip" "$work/check"
unpacked="$work/check/Harnix.app"
codesign --verify --deep --strict "$unpacked"
"$unpacked/Contents/MacOS/harnix" --check-connect --runtime-dir "$work/runtime"
