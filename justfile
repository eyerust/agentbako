export PATH := env('HOME') / '.cargo/bin:' + env('PATH')

# How many VMs run at once. Each takes 3 GB of memory, up to 4 CPUs and about 10 GB of disk space
machines := '2'

# Restores apt packages, which this box loses on every restart
setup:
    (~/.cargo/bin/cargo clippy --version && ~/.cargo/bin/cargo fmt --version) > /dev/null 2>&1 || curl --proto '=https' -fsSL --retry 5 https://sh.rustup.rs | sh -s -- -y --profile minimal -c clippy,rustfmt
    ~/.cargo/bin/cargo fmt --version > /dev/null
    sudo apt-get update -qq
    sudo apt-get install -y -qq --no-install-recommends qemu-system-x86 qemu-utils genisoimage

# Format, lint and fast tests
check: && test
    cargo fmt --check
    cargo clippy --all-targets -- -D warnings

# Fast tests only
test *args:
    cargo test {{args}}

# Real boxes in a Fedora VM of the host's version. The first run prepares it, which takes a while
test-vm *names:
    rustup target add x86_64-unknown-linux-musl
    cargo test --target x86_64-unknown-linux-musl --test vm -- --ignored --test-threads={{machines}} {{names}}

# One file that runs on any x86-64 Linux
build:
    rustup target add x86_64-unknown-linux-musl
    AGENTBAKO_COMMIT=$(git describe --always --dirty --exclude '*' --abbrev=10) cargo build --release --target x86_64-unknown-linux-musl
