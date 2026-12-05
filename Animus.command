#!/bin/zsh
set -eu
cd -- "${0:A:h}"

if ! /usr/bin/xcrun --find clang >/dev/null 2>&1; then
    print '首次启动需要 Apple 命令行工具。请完成安装后再次双击 Animus.command。'
    /usr/bin/xcode-select --install
    exit 0
fi

export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
if ! command -v cargo >/dev/null; then
    read -r 'answer?首次编译需要 Rust。现在从 rustup.rs 安装吗？[y/N] '
    [[ "$answer" == [yY] ]] || exit 0
    installer=$(mktemp -t animus-rustup)
    trap 'rm -f "$installer"' EXIT
    /usr/bin/curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs -o "$installer"
    /bin/sh "$installer" -y --profile minimal --default-toolchain stable
    rm -f "$installer"
    trap - EXIT
fi

print '正在检查并编译 Animus，首次启动需要下载依赖。'
cargo build --locked --manifest-path node/Cargo.toml --target-dir node/target
exec /usr/bin/python3 scripts/mac_chat.py
