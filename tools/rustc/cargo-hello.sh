# cargo-test: a new crate built with the defaults (no config, HOME from /etc/passwd).
cd /tmp
/usr/bin/cargo new --vcs none hello
cd hello
/usr/bin/cargo build --offline
echo build-status $?
target/debug/hello
echo hello-status $?
/usr/bin/cargo build --offline
echo rebuild-status $?
