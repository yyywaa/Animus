#!/bin/zsh
set -eu

REPO_ROOT="${0:A:h:h}"
APP_DIR="${1:-/Applications/Animus.app}"
if [[ "$APP_DIR" != *.app || "$APP_DIR" == "/" || "$APP_DIR" == "$HOME" ]]; then
  print -u2 "Refusing unsafe APP_DIR: $APP_DIR (must end with .app)"
  exit 1
fi
DESKTOP_DIR="$REPO_ROOT/desktop"
ASSETS_DIR="$DESKTOP_DIR/assets"
ICON_SVG="$ASSETS_DIR/icon.svg"
ICON_PNG="$ASSETS_DIR/icon.png"
ICON_ICNS="$ASSETS_DIR/Animus.icns"
ELECTRON_APP="$DESKTOP_DIR/node_modules/electron/dist/Electron.app"

if [[ ! -d "$ELECTRON_APP" ]]; then
  print -u2 "Electron.app not found at $ELECTRON_APP. Run 'pnpm --dir desktop install' first."
  exit 1
fi

mkdir -p "$(dirname "$APP_DIR")"

# 1. Always build fresh desktop renderer & Electron main
pnpm --dir "$DESKTOP_DIR" build

# 2. Render icon.svg -> true-alpha 1024px icon.png -> Animus.icns using built-in macOS WebKit + iconutil
if [[ -f "$ICON_SVG" ]]; then
  TMP_DIR=$(mktemp -d -t animus-icon)
  trap 'rm -rf "$TMP_DIR"' EXIT

  /usr/bin/swift - "$ICON_SVG" "$ICON_PNG" <<'SWIFT'
import AppKit
import Foundation
import WebKit

let svgURL = URL(fileURLWithPath: CommandLine.arguments[1])
let outURL = URL(fileURLWithPath: CommandLine.arguments[2])
let svg = try! String(contentsOf: svgURL, encoding: .utf8)

class Renderer: NSObject, WKNavigationDelegate {
  let webView: WKWebView
  override init() {
    let cfg = WKWebViewConfiguration()
    webView = WKWebView(frame: NSRect(x: 0, y: 0, width: 1024, height: 1024), configuration: cfg)
    webView.setValue(false, forKey: "drawsBackground")
    super.init()
    webView.navigationDelegate = self
  }
  func start() {
    let html = "<!doctype html><html><body style=\"margin:0;padding:0;background:transparent;overflow:hidden;\">\(svg)</body></html>"
    webView.loadHTMLString(html, baseURL: nil)
  }
  func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
    let snapCfg = WKSnapshotConfiguration()
    snapCfg.rect = NSRect(x: 0, y: 0, width: 1024, height: 1024)
    snapCfg.snapshotWidth = 1024
    webView.takeSnapshot(with: snapCfg) { image, err in
      guard let image = image,
            let tiff = image.tiffRepresentation,
            let rep = NSBitmapImageRep(data: tiff),
            let png = rep.representation(using: .png, properties: [:]) else {
        fputs("SVG snapshot failed: \(String(describing: err))\n", stderr)
        exit(1)
      }
      try! png.write(to: outURL)
      exit(0)
    }
  }
  func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
    fputs("SVG navigation failed: \(error)\n", stderr)
    exit(1)
  }
  func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
    fputs("SVG provisional navigation failed: \(error)\n", stderr)
    exit(1)
  }
}

let app = NSApplication.shared
app.setActivationPolicy(.prohibited)
let r = Renderer()
r.start()
app.run()
SWIFT

  /usr/bin/sips -z 1024 1024 "$ICON_PNG" --out "$ICON_PNG" >/dev/null

  ICONSET="$TMP_DIR/Animus.iconset"
  mkdir -p "$ICONSET"
  for sz in 16 32 128 256 512; do
    /usr/bin/sips -z $sz $sz "$ICON_PNG" --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null
    sz2=$((sz * 2))
    /usr/bin/sips -z $sz2 $sz2 "$ICON_PNG" --out "$ICONSET/icon_${sz}x${sz}@2x.png" >/dev/null
  done
  /usr/bin/iconutil -c icns "$ICONSET" -o "$ICON_ICNS"
fi

# 3. Assemble a genuine standalone macOS Electron .app (no shell wrapper, no Desktop TCC block)
rm -rf "$APP_DIR"
/bin/cp -R "$ELECTRON_APP" "$APP_DIR"

# Remove Electron's default demo app and embed Animus desktop bundle into Contents/Resources/app
rm -rf "$APP_DIR/Contents/Resources/default_app.asar" "$APP_DIR/Contents/Resources/app"
mkdir -p "$APP_DIR/Contents/Resources/app"
/bin/cp "$DESKTOP_DIR/package.json" "$APP_DIR/Contents/Resources/app/"
/bin/cp -R "$DESKTOP_DIR/dist" "$APP_DIR/Contents/Resources/app/"
/bin/cp -R "$DESKTOP_DIR/dist-electron" "$APP_DIR/Contents/Resources/app/"
/bin/cp -R "$ASSETS_DIR" "$APP_DIR/Contents/Resources/app/"

# Bundle compiled animus-node binary so Animus.app works standalone
if [[ -x "$REPO_ROOT/node/target/release/animus-node" ]]; then
  /bin/cp "$REPO_ROOT/node/target/release/animus-node" "$APP_DIR/Contents/Resources/animus-node"
elif [[ -x "$REPO_ROOT/node/target/debug/animus-node" ]]; then
  /bin/cp "$REPO_ROOT/node/target/debug/animus-node" "$APP_DIR/Contents/Resources/animus-node"
else
  print -u2 "animus-node binary not found in node/target/{release,debug}. Run 'cargo build --release' in node/ first."
  exit 1
fi

# Install custom Animus icon and update Info.plist metadata
if [[ -f "$ICON_ICNS" ]]; then
  /bin/cp "$ICON_ICNS" "$APP_DIR/Contents/Resources/Animus.icns"
  /bin/cp "$ICON_ICNS" "$APP_DIR/Contents/Resources/electron.icns"
fi

PLIST="$APP_DIR/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleName Animus" "$PLIST"
/usr/libexec/PlistBuddy -c "Set :CFBundleDisplayName Animus" "$PLIST" 2>/dev/null || \
  /usr/libexec/PlistBuddy -c "Add :CFBundleDisplayName string Animus" "$PLIST"
/usr/libexec/PlistBuddy -c "Set :CFBundleIdentifier dev.animus.desktop" "$PLIST"
/usr/libexec/PlistBuddy -c "Set :CFBundleIconFile Animus.icns" "$PLIST"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString 0.1.0" "$PLIST"

# Ad-hoc sign so macOS Gatekeeper / LaunchServices runs the modified bundle cleanly
/usr/bin/codesign --force --deep --sign - "$APP_DIR" >/dev/null 2>&1 || true
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$APP_DIR" >/dev/null 2>&1 || true
/usr/bin/touch "$APP_DIR"

print "Installed standalone $APP_DIR"
