#!/bin/sh
# Installs the newest agentbako into ~/.local/bin and lets it check this machine:
#   curl -fsSL https://github.com/eyerust/agentbako/releases/latest/download/install.sh | sh
set -eu

# Everything is in a function, so that a download that was cut off runs nothing
main() {
    [ "$(uname -sm)" = "Linux x86_64" ] || { echo "agentbako needs Linux on x86-64" >&2; exit 1; }
    from=https://github.com/eyerust/agentbako/releases/latest/download
    folder=$(mktemp -d)
    trap 'rm -rf "$folder"' EXIT
    cd "$folder"
    curl -fsSL --retry 5 --remote-name-all "$from/agentbako" "$from/SHA256SUMS"
    sha256sum --check --quiet SHA256SUMS
    install -D --mode=755 agentbako "$HOME/.local/bin/agentbako.new"
    mv "$HOME/.local/bin/agentbako.new" "$HOME/.local/bin/agentbako"
    echo "Installed $("$HOME/.local/bin/agentbako" --version)"
    # The script itself comes through the standard input, so questions need the terminal
    if (: < /dev/tty) 2> /dev/null; then "$HOME/.local/bin/agentbako" doctor < /dev/tty; fi
}
main
