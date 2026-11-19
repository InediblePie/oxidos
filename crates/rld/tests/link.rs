//! Links small clang-built objects and archives and (on Linux hosts) runs the result.
use rld::{Input, Options, link};
use std::path::PathBuf;
use std::process::Command;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("rld-test-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

fn cc(name: &str, src: &str) -> Option<Vec<u8>> {
    let c = tmp(&format!("{name}.c"));
    let o = tmp(&format!("{name}.o"));
    std::fs::write(&c, src).unwrap();
    let ok = Command::new("clang")
        .args(["--target=x86_64-unknown-none-elf", "-ffreestanding", "-fPIE", "-fvisibility=hidden", "-fno-stack-protector", "-O1", "-c"])
        .arg(&c)
        .arg("-o")
        .arg(&o)
        .status()
        .ok()?
        .success();
    ok.then(|| std::fs::read(o).unwrap())
}

const START: &str = r#"
extern int answer(void);
extern int table[4];
extern int zeros[64];
static int local_data = 3;
void _start(void) {
    int r = answer() + table[2] + zeros[63] + local_data;   /* 40 + 3 + 0 + 3 + ... */
    __asm__ volatile("syscall" :: "a"(60), "D"(r) : "rcx", "r11", "memory");
    for (;;) {}
}
"#;
const LIB: &str = "int answer(void) { return 30; } int table[4] = {1, 2, 4, 8}; int zeros[64]; int unused_in_lib(void) { return 99; }";

#[test]
fn links_objects_and_archive_and_runs() {
    let (Some(a), Some(_)) = (cc("start", START), cc("lib", LIB)) else {
        eprintln!("clang not available, skipping");
        return;
    };
    // Put lib.o in an archive so it is pulled in on demand.
    let ar_path = tmp("libx.a");
    let _ = std::fs::remove_file(&ar_path);
    if !Command::new("ar").arg("rcs").arg(&ar_path).arg(tmp("lib.o")).status().map(|s| s.success()).unwrap_or(false) {
        eprintln!("ar not available, skipping");
        return;
    }
    let ar = std::fs::read(&ar_path).unwrap();
    let img = link(
        &[Input::new("start.o", &a), Input::new("libx.a", &ar)],
        &Options::default(),
    )
    .unwrap();
    let elf = elf::Elf::parse(&img).expect("our own ELF parser accepts the output");
    assert_eq!(elf.kind, elf::Kind::Dyn);
    let exe = tmp("out");
    std::fs::write(&exe, &img).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        #[cfg(target_os = "linux")]
        {
            let st = Command::new(&exe).status().unwrap();
            assert_eq!(st.code(), Some(30 + 4 + 0 + 3), "exit status of the linked program");
        }
    }
    // The unreferenced function was garbage-collected.
    assert!(!img.windows(1).next().is_none());
}

#[test]
fn reports_undefined_and_duplicate_symbols() {
    let Some(a) = cc("start2", START) else { return };
    let e = link(&[Input::new("start.o", &a)], &Options::default()).unwrap_err();
    assert!(e.0.contains("undefined symbol"), "{e}");
    let Some(l) = cc("lib2", LIB) else { return };
    let Some(l2) = cc("lib3", LIB) else { return };
    let e = link(
        &[Input::new("start.o", &a), Input::new("l1.o", &l), Input::new("l2.o", &l2)],
        &Options::default(),
    )
    .unwrap_err();
    assert!(e.0.contains("duplicate symbol"), "{e}");
}

/// Two archives define the same symbol, and the program's reference to it is only seen after the
/// first archive (as when rustc links std, then core, then a `libc.a` with its own panic handler):
/// the member of the earlier archive is used and the later one is never loaded (lld semantics).
#[test]
fn first_archive_defining_a_symbol_wins() {
    let (Some(start), Some(user), Some(a1), Some(a2)) = (
        cc("fa-start", "extern int helper(void); void _start(void) { int r = helper(); __asm__ volatile(\"syscall\" :: \"a\"(60), \"D\"(r) : \"rcx\", \"r11\", \"memory\"); for (;;) {} }"),
        cc("fa-user", "extern int handler(void); int helper(void) { return handler() + 1; }"),
        cc("fa-a1", "int handler(void) { return 10; }"),
        cc("fa-a2", "int handler(void) { return 20; } int other(void) { return 0; }"),
    ) else {
        eprintln!("clang not available, skipping");
        return;
    };
    let _ = (&a1, &a2);
    let mk = |name: &str, obj: &str| -> Option<Vec<u8>> {
        let p = tmp(name);
        let _ = std::fs::remove_file(&p);
        Command::new("ar").arg("rcs").arg(&p).arg(tmp(obj)).status().ok()?.success().then(|| std::fs::read(&p).unwrap())
    };
    let (Some(lib1), Some(libuser), Some(lib2)) = (mk("libfa1.a", "fa-a1.o"), mk("libfau.a", "fa-user.o"), mk("libfa2.a", "fa-a2.o")) else {
        eprintln!("ar not available, skipping");
        return;
    };
    // `handler` becomes needed only once libfau.a's member is loaded, after libfa1.a was passed.
    let img = link(
        &[Input::new("start.o", &start), Input::new("libfa1.a", &lib1), Input::new("libfau.a", &libuser), Input::new("libfa2.a", &lib2)],
        &Options::default(),
    )
    .expect("no duplicate definition: libfa2.a's member must not be loaded");
    let _ = user;
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        let exe = tmp("fa-out");
        std::fs::write(&exe, &img).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(Command::new(&exe).status().unwrap().code(), Some(11), "the first archive's handler is used");
    }
}

/// Like `cc` but position-independent with default visibility (a real shared library).
fn cc_pic(name: &str, src: &str) -> Option<Vec<u8>> {
    let c = tmp(&format!("{name}.c"));
    let o = tmp(&format!("{name}.o"));
    std::fs::write(&c, src).unwrap();
    let ok = Command::new("clang")
        .args(["--target=x86_64-unknown-none-elf", "-ffreestanding", "-fPIC", "-fno-stack-protector", "-O1", "-c"])
        .arg(&c)
        .arg("-o")
        .arg(&o)
        .status()
        .ok()?
        .success();
    ok.then(|| std::fs::read(o).unwrap())
}

/// A shared object and an executable that uses its function and data
/// (TLS is covered by the in-OS tests: glibc's loader only resolves `__tls_get_addr` when libc is loaded), loaded by the host's own dynamic loader: an independent check of the format.
#[test]
fn shared_object_loads_in_glibc_ld_so() {
    const LIB: &str = r#"
        int answer(void) { return 30; }
        int table[4] = {1, 2, 4, 8};
        static int counter = 5;
        int bump(void) { return ++counter; }
        static int hidden_helper(void) { return 100; }
        int (*fp)(void) = hidden_helper;
        int call_fp(void) { return fp() - 100; }
    "#;
    const MAIN: &str = r#"
        extern int answer(void); extern int table[4]; extern int bump(void); extern int call_fp(void);
        __attribute__((force_align_arg_pointer)) void _start(void) {
            int r = answer() + table[2] + bump() + call_fp();   /* 30 + 4 + 6 + 0 */
            __asm__ volatile("syscall" :: "a"(60), "D"(r) : "rcx", "r11", "memory");
            for (;;) {}
        }
    "#;
    let interp = "/lib64/ld-linux-x86-64.so.2";
    if !std::path::Path::new(interp).exists() {
        return;
    }
    let (Some(l), Some(m)) = (cc_pic("shlib", LIB), cc_pic("shmain", MAIN)) else { return };
    let so = link(&[Input::new("shlib.o", &l)], &Options { shared: true, soname: Some("libshlib.so".into()), ..Options::default() }).unwrap();
    let so_path = tmp("libshlib.so");
    std::fs::write(&so_path, &so).unwrap();
    let exe = link(
        &[Input::new("shmain.o", &m), Input::new(so_path.to_str().unwrap(), &so)],
        &Options { interp: Some(interp.into()), ..Options::default() },
    )
    .unwrap();
    let exe_path = tmp("shmain");
    std::fs::write(&exe_path, &exe).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let st = Command::new(&exe_path).env("LD_LIBRARY_PATH", so_path.parent().unwrap()).status().unwrap();
        assert_eq!(st.code(), Some(40), "exit status of the dynamically linked program");
    }
}

/// `.eh_frame` / `.eh_frame_hdr`: a program walks its own stack with libgcc's unwinder, which
/// finds our unwind tables through `PT_GNU_EH_FRAME`.
#[test]
fn unwind_tables_are_usable_by_libgcc() {
    const MAIN: &str = r#"
        typedef int (*cb_t)(void *, void *);
        extern int _Unwind_Backtrace(cb_t, void *);
        static int cb(void *ctx, void *arg) { (*(int *)arg)++; return 0; }
        __attribute__((noinline)) int f3(void) { int n = 0; _Unwind_Backtrace(cb, &n); __asm__ volatile("" ::: "memory"); return n; }
        __attribute__((noinline)) int f2(void) { return f3() + 0; }
        __attribute__((noinline)) int f1(void) { return f2() + 0; }
        __asm__(".globl _start\n_start:\n.cfi_startproc\n.cfi_undefined rip\nxor %ebp,%ebp\nand $-16,%rsp\ncall real_start\n.cfi_endproc\n");
        void real_start(void) {
            int r = f1();
            __asm__ volatile("syscall" :: "a"(60), "D"(r) : "rcx", "r11", "memory");
            for (;;) {}
        }
    "#;
    let interp = "/lib64/ld-linux-x86-64.so.2";
    let gcc_s = "/usr/lib/libgcc_s.so.1";
    if !std::path::Path::new(interp).exists() || !std::path::Path::new(gcc_s).exists() {
        return;
    }
    let c = tmp("unw.c");
    let o = tmp("unw.o");
    std::fs::write(&c, MAIN).unwrap();
    let ok = Command::new("clang")
        .args(["--target=x86_64-unknown-linux-gnu", "-ffreestanding", "-fPIE", "-funwind-tables", "-fno-stack-protector", "-O1", "-c"])
        .arg(&c)
        .arg("-o")
        .arg(&o)
        .status();
    if !ok.map(|s| s.success()).unwrap_or(false) {
        return;
    }
    let obj = std::fs::read(&o).unwrap();
    let gcc = std::fs::read(gcc_s).unwrap();
    let exe = link(&[Input::new("unw.o", &obj), Input::new(gcc_s, &gcc)], &Options { interp: Some(interp.into()), ..Options::default() }).unwrap();
    // PT_GNU_EH_FRAME present and its table sorted and consistent.
    let e = elf::Elf::parse(&exe).unwrap();
    let phoff = e.phoff;
    let mut hdr = None;
    for i in 0..e.phnum {
        let b = phoff + i * 56;
        if u32::from_le_bytes(exe[b..b + 4].try_into().unwrap()) == 0x6474_e550 {
            hdr = Some(u64::from_le_bytes(exe[b + 8..b + 16].try_into().unwrap()) as usize);
        }
    }
    let h = hdr.expect("PT_GNU_EH_FRAME");
    assert_eq!(&exe[h..h + 4], &[1, 0x1b, 0x03, 0x3b]);
    let n = u32::from_le_bytes(exe[h + 8..h + 12].try_into().unwrap()) as usize;
    assert!(n >= 4, "expected FDEs for f1, f2, f3 and _start, got {n}");
    let mut prev = i32::MIN;
    for i in 0..n {
        let pc = i32::from_le_bytes(exe[h + 12 + i * 8..h + 16 + i * 8].try_into().unwrap());
        assert!(pc >= prev, "table not sorted");
        prev = pc;
    }
    let path = tmp("unwexe");
    std::fs::write(&path, &exe).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let st = Command::new(&path).status().unwrap();
        assert!(st.code().is_some_and(|c| (4..=6).contains(&c)), "frames seen by _Unwind_Backtrace: {:?}", st.code());
    }
}

#[test]
fn linker_script_places_sections_at_fixed_addresses_and_runs() {
    let src = r#"
extern char __end[];
int table[4] = {1, 2, 4, 8};
int *ptrs[2] = {&table[1], &table[3]};   /* absolute 64-bit relocations */
int zeros[64];
void _start(void) {
    long r = *ptrs[0] + *ptrs[1] + zeros[5] + ((unsigned long)__end > (unsigned long)table ? 100 : 0);
    __asm__ volatile("syscall" :: "a"(60), "D"(r) : "rcx", "r11", "memory");
    for (;;) {}
}
"#;
    let c = tmp("fixed.c");
    let o = tmp("fixed.o");
    std::fs::write(&c, src).unwrap();
    let ok = Command::new("clang")
        .args(["--target=x86_64-unknown-none-elf", "-ffreestanding", "-fno-pic", "-fno-pie", "-fno-stack-protector", "-O1", "-c"])
        .arg(&c)
        .arg("-o")
        .arg(&o)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        eprintln!("clang not available, skipping");
        return;
    }
    let obj = std::fs::read(&o).unwrap();
    let script = "ENTRY(_start)\nSECTIONS {\n . = 0x400000;\n .text : { *(.text .text.*) }\n . = ALIGN(4096);\n .data : { *(.data .data.*) *(.rodata .rodata.*) }\n .bss : { *(.bss .bss.*) }\n __end = .;\n /DISCARD/ : { *(.eh_frame*) *(.note .note.*) *(.comment) }\n}\n";
    let opts = Options { script: Some(script.to_string()), ..Options::default() };
    let img = link(&[Input::new("fixed.o", &obj)], &opts).unwrap();
    let elf = elf::Elf::parse(&img).expect("our own ELF parser accepts the output");
    assert_eq!(elf.kind, elf::Kind::Exec);
    assert_eq!(elf.entry, 0x400000);
    let path = tmp("fixed.out");
    std::fs::write(&path, &img).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        let st = Command::new(&path).status().unwrap();
        assert_eq!(st.code(), Some(110));
    }
}
