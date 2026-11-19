//! The initial ramdisk: a ustar archive passed by Limine as the first module.

use ustar::{Archive, Entry};

pub fn data() -> Option<&'static [u8]> {
    let m = crate::boot::MODULES.get_response()?;
    let f = m.modules().first()?;
    // SAFETY: Limine maps the module in the HHDM and keeps it (bootloader-reclaimable, never freed by us).
    Some(unsafe { core::slice::from_raw_parts(f.addr(), f.size() as usize) })
}

pub fn entries() -> impl Iterator<Item = Entry<'static>> {
    Archive::new(data().unwrap_or(&[])).filter_map(|e| match e {
        Ok(e) => Some(e),
        Err(err) => {
            warn!("initramfs: bad archive entry: {err:?}");
            None
        }
    })
}

pub fn find(path: &str) -> Option<&'static [u8]> {
    let p = path.trim_start_matches('/');
    entries().find(|e| e.path == p && e.kind == ustar::Kind::File).map(|e| e.data)
}
