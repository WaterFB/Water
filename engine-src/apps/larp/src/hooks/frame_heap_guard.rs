//! Shared constants asked for before the title has its frame heaps.
//!
//! When a context gets the title's shared constants and this thread has some
//! of its own (bit 3 of its flags), the title copies the 0x7FC bytes into
//! heap 1 of its frame heaps. During the start the render thread can do that
//! seconds before the heaps are laid out. All the heap's words are 0 then,
//! the request does not fit, and the title stops at an assertion
//! (`0x80000003` at `+0x31f50`, "Game Init", frame 0; seen now and then on
//! VODKA, Tequila and Water).
//!
//! Until the heap is there we leave that one step out. That is what the
//! function itself does when the thread has no constants of its own. It does
//! not take the bit back, so the constants go out with the next context after
//! the heaps are laid out. Nothing waits. `LARP_FRAME_HEAP_GUARD=0` turns
//! this off.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// `(tables, context, buffer)`: gives a context the shared constants; from
/// `buffer`, or, where that is null, by the copy above.
const GIVE: usize = 0x4e3_10f0;
/// push r14, rsi, rdi, rbp, rbx; sub rsp, 70h.
const GIVE_ENTRY: [u8; 10] = [0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x70];
/// The heap the copy goes to.
const HEAP: usize = 1;

type Give = extern "system" fn(u64, u64, u64) -> u64;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// Addresses of the heap's current base and its first buffer.
static WORDS: OnceLock<[usize; 2]> = OnceLock::new();
static LAID_OUT: AtomicBool = AtomicBool::new(false);
static LEFT_OUT: AtomicU32 = AtomicU32::new(0);

/// The layout writes the base first and the buffer after it, so with the
/// buffer both are there. A heap that is full has them too: that stop is the
/// title's own business.
fn laid_out(base: &AtomicU64, buffer: &AtomicU64) -> bool {
    buffer.load(Ordering::Acquire) != 0 && base.load(Ordering::Acquire) != 0
}

/// The call that copies into the heap: for a context, with no buffer given.
fn copies(context: u64, buffer: u64) -> bool {
    context != 0 && buffer == 0
}

#[cold]
#[inline(never)]
fn heap_is_there() -> bool {
    // SAFETY: aligned words in the data of the image, which stays mapped.
    let there = WORDS.get().is_none_or(|w| unsafe { laid_out(&*(w[0] as *const AtomicU64), &*(w[1] as *const AtomicU64)) });
    if there && !LAID_OUT.swap(true, Ordering::Relaxed) {
        let left_out = LEFT_OUT.load(Ordering::Relaxed);
        tracing::info!(left_out, "hook: the title's frame heaps are there (LARP_FRAME_HEAP_GUARD)");
    }
    there
}

extern "system" fn give(tables: u64, context: u64, buffer: u64) -> u64 {
    if !LAID_OUT.load(Ordering::Relaxed) && copies(context, buffer) && !heap_is_there() {
        LEFT_OUT.fetch_add(1, Ordering::Relaxed);
        return 0;
    }
    // SAFETY: the function as it was, three integer arguments.
    let original: Give = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    original(tables, context, buffer)
}

/// Call before the title runs.
pub(super) fn install(hash: &str, base: usize) {
    if std::env::var("LARP_FRAME_HEAP_GUARD").is_ok_and(|v| v.trim() == "0") || !super::WATCHDOG_BUILD.eq_ignore_ascii_case(hash) {
        return;
    }
    let Some(heaps) = larp_game::hooks::hooks(hash).and_then(|h| h.heap_events).map(|e| e.frame_heaps) else {
        return;
    };
    let words = [base + heaps.base + HEAP * 8, base + heaps.buffers + HEAP * heaps.buffer_stride];
    if WORDS.set(words).is_err() {
        return;
    }
    // SAFETY: the function of this exact image, whose entry the loader
    // compares, with none of its bytes relative; no title code runs yet.
    match unsafe { larp_loader::detour(base + GIVE, &GIVE_ENTRY, &[], give as *const () as usize, &ORIGINAL) } {
        Ok(()) => tracing::info!("hook: shared constants wait for the title's frame heaps (LARP_FRAME_HEAP_GUARD)"),
        Err(error) => tracing::warn!(%error, "hook: shared constants are not kept from frame heaps that are not there"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_heap_is_there_with_its_base_and_first_buffer() {
        let there = |base, buffer| laid_out(&AtomicU64::new(base), &AtomicU64::new(buffer));
        assert!(!there(0, 0));
        assert!(!there(0x1000, 0));
        assert!(!there(0, 0x1000));
        assert!(there(0x1000, 0x1000));
        // Another of its buffers is in use.
        assert!(there(0x9000, 0x1000));
    }

    #[test]
    fn only_the_copy_into_the_heap_is_left_out() {
        assert!(copies(0x10, 0));
        assert!(!copies(0x10, 0x20));
        assert!(!copies(0, 0));
        assert!(!copies(0, 0x20));
    }

    /// The words are those of the heap in the crash (`+0x77ae1d0` and on).
    #[test]
    fn the_words_are_those_of_the_retail_build() {
        let heaps = larp_game::hooks::hooks(super::super::WATCHDOG_BUILD).unwrap().heap_events.unwrap().frame_heaps;
        assert_eq!(heaps.base + HEAP * 8, 0x77a_e318);
        assert_eq!(heaps.buffers + HEAP * heaps.buffer_stride, 0x77a_e1e8);
    }

    #[test]
    fn copies_start_once_the_heap_is_laid_out() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        extern "system" fn original(_: u64, _: u64, _: u64) -> u64 {
            CALLS.fetch_add(1, Ordering::Relaxed);
            7
        }
        static HEAP_WORDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
        ORIGINAL.store(original as *const () as usize, Ordering::Release);
        WORDS.set([HEAP_WORDS[0].as_ptr() as usize, HEAP_WORDS[1].as_ptr() as usize]).unwrap();
        assert_eq!((give(1, 2, 0), CALLS.load(Ordering::Relaxed)), (0, 0));
        // The other uses of the function go on meanwhile.
        assert_eq!((give(1, 0, 0), give(1, 2, 3), CALLS.load(Ordering::Relaxed)), (7, 7, 2));
        HEAP_WORDS[0].store(0x1000, Ordering::Release);
        assert_eq!(give(1, 2, 0), 0);
        HEAP_WORDS[1].store(0x1000, Ordering::Release);
        assert_eq!((give(1, 2, 0), CALLS.load(Ordering::Relaxed)), (7, 3));
        assert_eq!(LEFT_OUT.load(Ordering::Relaxed), 2);
    }
}
