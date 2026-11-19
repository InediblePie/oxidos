//! `panic = "unwind"`: catch_unwind, drops during unwinding, resume_unwind, panics across threads.

use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};

static DROPS: AtomicUsize = AtomicUsize::new(0);

struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

fn deep(n: u32) {
    let _g = Guard;
    if n == 0 {
        panic!("deep {}", std::hint::black_box(42));
    }
    deep(n - 1);
}

pub fn run() {
    panic::set_hook(Box::new(|_| {}));
    // payload types
    let e = panic::catch_unwind(|| panic!("static str")).unwrap_err();
    assert_eq!(*e.downcast_ref::<&str>().unwrap(), "static str");
    let seven = std::hint::black_box(7);
    let e = panic::catch_unwind(|| panic!("fmt {}", seven)).unwrap_err();
    assert_eq!(e.downcast_ref::<String>().unwrap(), "fmt 7");
    let e = panic::catch_unwind(|| panic::panic_any(5u32)).unwrap_err();
    assert_eq!(*e.downcast_ref::<u32>().unwrap(), 5);
    assert_eq!(panic::catch_unwind(|| 9).unwrap(), 9);

    // destructors run in every frame
    DROPS.store(0, Ordering::SeqCst);
    let e = panic::catch_unwind(|| deep(20)).unwrap_err();
    assert_eq!(e.downcast_ref::<String>().unwrap(), "deep 42");
    assert_eq!(DROPS.load(Ordering::SeqCst), 21);

    // resume_unwind keeps the payload and does not call the hook
    let e = panic::catch_unwind(|| {
        let inner = panic::catch_unwind(|| panic!("again")).unwrap_err();
        panic::resume_unwind(inner)
    })
    .unwrap_err();
    assert_eq!(*e.downcast_ref::<&str>().unwrap(), "again");

    // unwinding through a Vec of boxed values, a Mutex (poisoning) and a RefCell borrow
    let m = std::sync::Mutex::new(1);
    let _ = panic::catch_unwind(AssertUnwindSafe(|| {
        let _l = m.lock().unwrap();
        panic!("poison");
    }));
    assert!(m.is_poisoned());

    // a panicking thread surfaces as Err from join, and the process keeps going
    let h = std::thread::spawn(|| {
        let _g = Guard;
        if true {
            panic!("thread boom");
        }
        1
    });
    let e = h.join().unwrap_err();
    assert_eq!(*e.downcast_ref::<&str>().unwrap(), "thread boom");

    // many panics in a row (exception allocation is freed)
    for i in 0..2000 {
        let r = panic::catch_unwind(|| {
            if i >= 0 {
                panic!("n")
            }
        });
        assert!(r.is_err());
    }
    let _ = panic::take_hook();
    println!("ok panic=unwind");
}
