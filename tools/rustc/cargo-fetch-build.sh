# cargo-fetch-test, with a working rustc on the machine: build and run the program that uses the
# fetched crate (run after cargo-fetch.sh; same variables).
cd /tmp/fetchme
$CARGO build
echo fetch-build-status $?
target/debug/fetchme
echo fetch-run-status $?
