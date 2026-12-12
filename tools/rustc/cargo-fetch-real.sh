# cargo-fetch-test --real: cargo fetches crates from the real crates.io (needs the host's internet
# through QEMU's NAT; certificates come from the compiled-in Mozilla roots).
n=0; while [ $n -lt 40 ]; do if grep -q 'ipv4 10' /sys/net; then break; fi; sleep 1; n=$((n+1)); done
echo "NET waited $n"
sntp -s
date
cd /tmp
$CARGO new --vcs none realfetch
cd realfetch
echo 'itoa = "1"' >> Cargo.toml
echo 'hex = "0.4"' >> Cargo.toml
$CARGO fetch
echo real-fetch-status $?
ls /root/.cargo/registry/src/
echo real-listing-status $?
