# ws-test: the std workspaces (userstd, programs/std) built on the machine, as a developer would.
cd /root/ws/userstd
echo start-uptime; uptime
/usr/bin/cargo build --release --offline --workspace
echo ws-all-status $?
uptime
cd target/release
./hello-std
echo ws-hello-status $?
export LIBCMIX=from-the-kernel
./libcmix
echo ws-libcmix-status $?
cd /root/ws/programs/std
# Without LTO: this checks that the programs build here, and it is much quicker.
export CARGO_PROFILE_RELEASE_LTO=false
/usr/bin/cargo build --release --offline --workspace
echo ws-programs-status $?
unset CARGO_PROFILE_RELEASE_LTO
target/release/wc /etc/passwd
echo ws-wc-status $?
