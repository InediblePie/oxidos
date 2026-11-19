mkdir -p /root/.cargo
cp /root/cargo-home.toml /root/.cargo/config.toml
cd /root/ws
echo start-uptime; uptime
/usr/bin/cargo build --release --offline --package kernel --target x86_64-unknown-none
echo kernel-status $?
uptime
install --image /root/boot.img --kernel target/x86_64-unknown-none/release/kernel
echo image-status $?
ls -l /root/boot.img
sync
echo done-marker
