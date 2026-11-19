# rustc-test (cargo xtask rustc-test): plain rustc invocations, no flags or environment needed.
# The shell has no PATH search yet, hence /usr/bin/rustc.
/usr/bin/rustc --version
cd /tmp
/usr/bin/rustc -o /tmp/hello /usr/lib/rustos/examples/rustc/hello_std.rs
/tmp/hello
/usr/bin/rustc -C panic=abort -o /tmp/nostd /usr/lib/rustos/examples/rustc/nostd.rs
/tmp/nostd
echo nostd-exit $?
/usr/bin/rustc --crate-type proc-macro --crate-name pm -o /tmp/libpm.so /usr/lib/rustos/examples/rustc/pm.rs
/usr/bin/rustc --extern pm=/tmp/libpm.so -o /tmp/use_pm /usr/lib/rustos/examples/rustc/use_pm.rs
/tmp/use_pm
/usr/bin/rustc -o /tmp/bad /usr/lib/rustos/examples/rustc/compile_error.rs
echo compile-error-exit $?
export RUSTC_BOOTSTRAP=1
echo spec-begin
/usr/bin/rustc -Zunstable-options --print target-spec-json
echo spec-end
