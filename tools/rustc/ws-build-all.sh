# ws-test: the userstd workspace built on the machine, as a developer would.
cd /root/ws/userstd
echo start-uptime; uptime
/usr/bin/cargo build --release --offline --workspace
echo ws-all-status $?
uptime
cd target/release
./hello-std
echo ws-hello-status $?
./wc /etc/passwd
echo ws-wc-status $?
export LIBCMIX=from-the-kernel
./libcmix
echo ws-libcmix-status $?
