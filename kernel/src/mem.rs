//! Physical memory access through Limine's higher-half direct map (HHDM).
//! M3 replaces the ad-hoc uses with a real physical memory manager.

/// Virtual address at which `phys` is visible in the HHDM.
pub fn phys_to_virt(phys: u64) -> u64 {
    let hhdm = crate::boot::HHDM.get_response().expect("no HHDM response");
    hhdm.offset() + phys
}
