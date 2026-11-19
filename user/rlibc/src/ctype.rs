//! `<ctype.h>` for the C locale (ASCII).
use core::ffi::c_int;

macro_rules! class {
    ($name:ident, $c:ident, $e:expr) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn $name($c: c_int) -> c_int {
            ($e) as c_int
        }
    };
}

class!(isalpha, c, (c as u8 as char).is_ascii_alphabetic() && (0..256).contains(&c));
class!(isdigit, c, (b'0' as c_int..=b'9' as c_int).contains(&c));
class!(isalnum, c, (0..256).contains(&c) && (c as u8).is_ascii_alphanumeric());
class!(isspace, c, matches!(c, 9..=13 | 32));
class!(isupper, c, (b'A' as c_int..=b'Z' as c_int).contains(&c));
class!(islower, c, (b'a' as c_int..=b'z' as c_int).contains(&c));
class!(isprint, c, (32..127).contains(&c));
class!(isgraph, c, (33..127).contains(&c));
class!(ispunct, c, (33..127).contains(&c) && !(c as u8).is_ascii_alphanumeric());
class!(iscntrl, c, (0..32).contains(&c) || c == 127);
class!(isxdigit, c, (0..256).contains(&c) && (c as u8).is_ascii_hexdigit());
class!(isblank, c, c == 32 || c == 9);

#[unsafe(no_mangle)]
pub extern "C" fn toupper(c: c_int) -> c_int {
    if (b'a' as c_int..=b'z' as c_int).contains(&c) { c - 32 } else { c }
}

#[unsafe(no_mangle)]
pub extern "C" fn tolower(c: c_int) -> c_int {
    if (b'A' as c_int..=b'Z' as c_int).contains(&c) { c + 32 } else { c }
}
