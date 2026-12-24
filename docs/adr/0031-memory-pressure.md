# ADR 0031: Memory pressure: unloading tabs, and what is ended first

Status: accepted

## Context
The browser uses a page process per tab, about 100-200 MiB each and up to 20 tabs. When RAM ran out, the kernel ended the process with the most resident memory (ADR 0004), WebKit did nothing to free any (the port has no memory-pressure handler), and creating a kernel stack with no free frame panicked the kernel.

## Decisions
- **No panic for a stack.** `KStack::new` returns `None`; `spawn`, `fork` and `thread_create` then fail with `NoMem`. It drops clean cached disk blocks before giving up. The kernel's own threads, made at boot, still panic.
- **A larger reserve.** User memory leaves 8 MiB of frames (`pmm::USER_RESERVE`, was 1 MiB) for kernel stacks and page tables.
- **The kernel heap is sized from RAM**: a sixty-fourth, 32 to 256 MiB (it was 32 MiB). It does not grow, running out panics, and what it holds grows with RAM: about 50 bytes per tmpfs page, 130 per cached block (the cache may hold an eighth of RAM, which on 8 GiB would have needed all of the old heap), an entry per shared frame. Three open tabs used 11 MiB, and filling `/tmp` on top of them panicked an 8 GiB laptop.
- **tmpfs holds at most half of RAM** (`NoSpc` after that): the OOM killer cannot free it.
- **Volunteers go first.** A process writes `first` to `/dev/oom` to be ended before any other. It can only volunteer itself, so the device is open to all, and it is a device so that the syscall ABI does not change. The largest volunteer holding at least 16 MiB goes; with none, the largest process (`mm::oom`, host-tested). `exec` withdraws the offer; `fork` and `spawn` do not pass it on.
- **The browser's page processes volunteer**, since the browser can load a tab again.
- **Hidden tabs are unloaded** before it comes to that. The window reads `/sys/mem` every second. With less than an eighth of RAM to be had (at least 192 MiB, at most 1 GiB; `BROWSER_LOW_MEMORY_MIB` overrides), it closes the page of the tab left longest ago, one a second, keeping WebKit's session state. Selecting the tab loads the page again with its back and forward history. Tabs playing audio go last, and one left under 10 s ago stays unless less than half the mark is left.
- **A visible tab whose process ends** says so and waits for reload: loading it by itself could run out again at once.

## Consequences
- An unloaded page loses what only its process knew: form input, scripts' state, a video's place.
- One tab on screen can still use all of memory; the kernel then ends its process.
- `/sys/mem`'s `free_kib` plus clean block cache stands for what can be had. Page-cache and tmpfs memory are not counted.
- Not done: swap and compressed memory. Both need the kernel to take pages from a running process, which it cannot.
