mkdir -p /root/.cargo
cp /root/cargo-home.toml /root/.cargo/config.toml
cd /root/ws
echo start-uptime; uptime
/usr/bin/cargo build --release --offline --package kernel --features selftest --target x86_64-unknown-none
echo kernel-status $?
uptime
ls -l target/x86_64-unknown-none/release/kernel
