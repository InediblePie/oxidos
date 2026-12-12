# cargo-fetch-test: cargo fetches a crate from a registry over HTTPS (the host's mock, 10.0.2.2).
# The config and the CA arrive in /root (cargo-config.toml, ca.pem, other-ca.pem). CARGO and RUSTC
# name the binaries (installed ones with a toolchain, /root/cargo and /root/rustc without).
n=0; while [ $n -lt 40 ]; do if grep -q 'ipv4 10' /sys/net; then break; fi; sleep 1; n=$((n+1)); done
echo "NET waited $n"
mkdir -p /root/.cargo
cp /root/cargo-config.toml /root/.cargo/config.toml
cd /tmp
$CARGO new --vcs none fetchme
cd fetchme
echo 'tiny = "0.1"' >> Cargo.toml
echo 'fn main() { println!("answer {}", tiny::answer()); }' > src/main.rs
$CARGO fetch
echo fetch-status $?
cat /root/.cargo/registry/src/*/tiny-0.1.0/src/lib.rs
echo fetched-source-status $?
# The second time everything is cached: no network needed.
$CARGO fetch --offline
echo fetch-offline-status $?
# Without the registry's CA the transfer must fail, loudly.
mkdir -p /tmp/untrusted
cd /tmp/untrusted
$CARGO new --vcs none u2
cd u2
echo 'tiny = "0.1"' >> Cargo.toml
export CARGO_HOME=/tmp/untrusted-home
mkdir -p $CARGO_HOME
cp /root/cargo-config.toml $CARGO_HOME/config.toml
export CARGO_HTTP_CAINFO=/root/other-ca.pem
$CARGO fetch
echo untrusted-status $?
