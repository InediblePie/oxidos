//! std program, dynamically linked: loads a std-based cdylib plugin with `dl::Library`.
use std::os::rustos::dl::Library;

fn main() {
    let lib = Library::open("libstdplug.so").expect("open libstdplug.so");
    // SAFETY: the symbol has this signature in the plugin.
    let greet: unsafe extern "C" fn(*const u8, usize, *mut u8, usize) -> usize =
        unsafe { std::mem::transmute(lib.symbol("stdplug_greet").expect("symbol")) };
    let mut buf = [0u8; 128];
    for i in 1..=2 {
        let n = unsafe { greet(b"world".as_ptr(), 5, buf.as_mut_ptr(), buf.len()) };
        let s = std::str::from_utf8(&buf[..n]).unwrap();
        println!("{s}");
        assert_eq!(s, format!("hello world #{i} (2 distinct lengths)"));
    }
    assert!(Library::open("libmissing.so").is_err());

    // A panic raised here unwinds through the plugin's frames and is caught here again: the
    // unwinder must see the library (dl_iterate_phdr goes to the interpreter's object list).
    // SAFETY: the symbol has this signature in the plugin.
    let call: unsafe extern "C-unwind" fn(extern "C-unwind" fn(u32) -> u32, u32) -> u32 =
        unsafe { std::mem::transmute(lib.symbol("stdplug_call").expect("symbol stdplug_call")) };
    extern "C-unwind" fn double_or_panic(x: u32) -> u32 {
        if x == 7 {
            panic!("seven");
        }
        x * 2
    }
    assert_eq!(unsafe { call(double_or_panic, 4) }, 9);
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let r = std::panic::catch_unwind(|| unsafe { call(double_or_panic, 7) });
    std::panic::set_hook(prev);
    assert_eq!(r.unwrap_err().downcast_ref::<&str>(), Some(&"seven"));
    println!("dltest: unwound through the plugin");

    // dladdr finds the library and the symbol an address belongs to.
    #[repr(C)]
    struct DlInfo {
        fname: *const std::ffi::c_char,
        fbase: usize,
        sname: *const std::ffi::c_char,
        saddr: usize,
    }
    unsafe extern "C" {
        fn dladdr(addr: *const u8, info: *mut DlInfo) -> i32;
    }
    // SAFETY: only the address is used.
    let addr = unsafe { lib.symbol("stdplug_greet") }.unwrap() as *const u8;
    let mut info = DlInfo { fname: std::ptr::null(), fbase: 0, sname: std::ptr::null(), saddr: 0 };
    assert_eq!(unsafe { dladdr(addr.wrapping_add(3), &mut info) }, 1, "dladdr found nothing");
    let cs = |p| unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned();
    assert_eq!((cs(info.fname), cs(info.sname), info.saddr), ("libstdplug.so".to_string(), "stdplug_greet".to_string(), addr as usize));
    println!("dltest ok");
    std::process::exit(11);
}
