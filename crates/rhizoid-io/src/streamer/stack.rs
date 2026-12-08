//! Room on the stack for objects nested hundreds deep (a geometry's
//! volumes, nodes, volumes, …), without `unsafe` and without a C
//! toolchain: once a recursion has taken [`FIRST`] of the stack of the
//! thread it started on, it goes on on a thread of its own, with a stack of
//! [`HOP_STACK`]; and so on, past [`HOP_BUDGET`] of that one. Stacks grow
//! down on every target this runs on. On `wasm32`, which has no threads,
//! the depth limit is lower instead.

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::cell::Cell;
    use std::sync::Mutex;

    /// What a recursion may take of the stack of the thread it starts on:
    /// a thread of 256 KiB holds it, with its caller and a level past it in
    /// a debug build on Windows, whose frames are large.
    pub(super) const FIRST: usize = 64 << 10;
    /// The stack of a thread a recursion goes on on.
    pub(super) const HOP_STACK: usize = 16 << 20;
    /// What it may take of it.
    pub(super) const HOP_BUDGET: usize = 12 << 20;

    thread_local! {
        /// Where the outermost recursion of the thread started, what it may
        /// take below that, and how many of its steps are open.
        static STACK: Cell<(usize, usize, u32)> = const { Cell::new((0, FIRST, 0)) };
    }

    /// Closes a step, however it ends.
    struct Step;

    impl Drop for Step {
        fn drop(&mut self) {
            STACK.with(|s| {
                let (base, budget, open) = s.get();
                s.set((base, budget, open.saturating_sub(1)));
            });
        }
    }

    pub(crate) fn deeper<R: Send>(f: impl FnOnce() -> R + Send) -> R {
        let mark = 0_u8;
        let here = core::ptr::from_ref(&mark) as usize;
        let (base, budget, open) = STACK.get();
        let base = if open == 0 { here } else { base };
        if base.saturating_sub(here) > budget {
            return hop(f);
        }
        STACK.set((base, budget, open + 1));
        let _step = Step;
        f()
    }

    /// Runs `f` on a thread of a stack of its own.
    #[cold]
    fn hop<R: Send>(f: impl FnOnce() -> R + Send) -> R {
        let slot = Mutex::new(Some(f));
        let ran = std::thread::scope(|s| {
            let spawned = std::thread::Builder::new()
                .name("rhizoid-deep".to_owned())
                .stack_size(HOP_STACK)
                .spawn_scoped(s, || {
                    STACK.set((0, HOP_BUDGET, 0));
                    let f = slot.lock().ok().and_then(|mut f| f.take());
                    f.map(|f| f())
                });
            match spawned {
                Ok(h) => h.join().unwrap_or_else(|p| std::panic::resume_unwind(p)),
                Err(_) => None,
            }
        });
        // No thread to be had (out of threads or memory): here, then, as
        // deep as the stack goes; a stack too small overflows.
        ran.unwrap_or_else(|| {
            let f = slot.into_inner().ok().flatten();
            f.map_or_else(|| unreachable!("run once"), |f| f())
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::deeper;

/// Runs `f`, which recurses: on `wasm32`, as it is.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn deeper<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    f()
}

/// Runs `f` on a thread of 256 KiB, far below a test thread's 2 MiB: a
/// recursion with no bound, or one that takes more than [`deeper`] lets it
/// before it moves to a thread of its own, overflows here on every run. A
/// panic in `f` is the caller's, its message kept; an overflow aborts the
/// process.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn on_small_stack<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    std::thread::Builder::new()
        .name("rhizoid-test-small-stack".to_owned())
        .stack_size(256 << 10)
        .spawn(f)
        .expect("spawn")
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::native::{FIRST, HOP_BUDGET};
    use super::*;

    fn down(n: u32) -> (u32, usize) {
        if n == 0 {
            let mark = 0_u8;
            return (0, core::ptr::from_ref(&mark) as usize);
        }
        // A frame of some size, as the decoder's are.
        let pad = [n; 512];
        let (deepest, at) = deeper(|| down(n - 1));
        (deepest.max(pad[usize::try_from(n).unwrap_or(0) % 512]), at)
    }

    /// A recursion far deeper than a small thread's stack goes on on
    /// threads of their own; one that is not stays where it is.
    #[test]
    fn deep_recursions_hop_to_threads_of_their_own() {
        let run = on_small_stack(|| {
            let here = std::thread::current().id();
            let shallow = deeper(|| std::thread::current().id());
            assert_eq!(shallow, here);
            down(20_000).0
        });
        assert_eq!(run, 20_000);
        const { assert!(FIRST < HOP_BUDGET) };
    }

    /// Goes down the stack without [`deeper`], from `start`, past `FIRST`
    /// and a quarter, then runs `f` there.
    fn plain_down<R>(start: usize, f: impl FnOnce() -> R) -> R {
        let pad = std::hint::black_box([0_u8; 256]);
        let here = core::ptr::from_ref(&pad) as usize;
        if start.saturating_sub(here) > FIRST + FIRST / 4 {
            return f();
        }
        let out = plain_down(start, f);
        std::hint::black_box(pad);
        out
    }

    /// A recursion that has ended takes nothing from the next: one that
    /// starts deeper on the same thread stays on it.
    #[test]
    fn recursions_that_ended_are_forgotten() {
        on_small_stack(|| {
            let here = std::thread::current().id();
            deeper(|| ());
            let mark = 0_u8;
            let start = core::ptr::from_ref(&mark) as usize;
            let below = plain_down(start, || deeper(|| std::thread::current().id()));
            assert_eq!(below, here);
        });
    }
}
