//! Limine boot protocol requests. All statics live in the `.requests` output
//! section (see linker.ld) between start/end markers.

use limine::BaseRevision;
use limine::request::{
    BootloaderInfoRequest, ExecutableCmdlineRequest, FramebufferRequest, HhdmRequest, MemoryMapRequest, ModuleRequest, MpRequest,
    RequestsEndMarker, RequestsStartMarker, RsdpRequest,
};

#[used]
#[unsafe(link_section = ".requests_start_marker")]
static START: RequestsStartMarker = RequestsStartMarker::new();

#[used]
#[unsafe(link_section = ".requests")]
pub static BASE_REVISION: BaseRevision = BaseRevision::new();

#[used]
#[unsafe(link_section = ".requests")]
pub static BOOTLOADER_INFO: BootloaderInfoRequest = BootloaderInfoRequest::new();
#[used]
#[unsafe(link_section = ".requests")]
pub static HHDM: HhdmRequest = HhdmRequest::new();
#[used]
#[unsafe(link_section = ".requests")]
pub static FRAMEBUFFER: FramebufferRequest = FramebufferRequest::new();
#[used]
#[unsafe(link_section = ".requests")]
pub static MEMORY_MAP: MemoryMapRequest = MemoryMapRequest::new();
#[used]
#[unsafe(link_section = ".requests")]
pub static RSDP: RsdpRequest = RsdpRequest::new();
#[used]
#[unsafe(link_section = ".requests")]
pub static MODULES: ModuleRequest = ModuleRequest::new();

#[used]
#[unsafe(link_section = ".requests")]
pub static CMDLINE: ExecutableCmdlineRequest = ExecutableCmdlineRequest::new();

/// The kernel command line from `limine.conf` (`cmdline:`), or "".
pub fn cmdline() -> &'static str {
    CMDLINE.get_response().and_then(|r| r.cmdline().to_str().ok()).unwrap_or("")
}

/// GUID (GPT on-disk byte order) of the partition Limine loaded the boot files from, if it
/// reports one. Used to find the disk the system booted from.
pub fn boot_partition_guid() -> Option<[u8; 16]> {
    let m = MODULES.get_response()?.modules().first()?;
    let u = m.gpt_partition_id()?;
    let mut g = [0u8; 16];
    g[0..4].copy_from_slice(&u.a.to_le_bytes());
    g[4..6].copy_from_slice(&u.b.to_le_bytes());
    g[6..8].copy_from_slice(&u.c.to_le_bytes());
    g[8..16].copy_from_slice(&u.d);
    Some(g)
}

/// Is `flag` one of the space-separated words of the kernel command line (e.g. `noxhci`)?
pub fn has_flag(flag: &str) -> bool {
    cmdline().split_whitespace().any(|w| w == flag)
}

#[used]
#[unsafe(link_section = ".requests")]
pub static SMP: MpRequest = MpRequest::new();

#[used]
#[unsafe(link_section = ".requests_end_marker")]
static END: RequestsEndMarker = RequestsEndMarker::new();
