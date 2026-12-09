//! Room on the stack for objects nested hundreds deep (a geometry's
//! volumes, nodes, volumes, …), without `unsafe` and without a C
//! toolchain: once a recursion has taken [`FIRST`] of the stack of the
//! thread it started on, it goes on on a thread of its own, with a stack of
//! [`HOP_STACK`]; and so on, past [`HOP_BUDGET`] of that one. Stacks grow
//! down on every target this runs on. On `wasm32`, which has no threads,
//! the depth limit is lower instead.
//!
//! What a recursion has taken is measured by the address of a local. Under
//! `AddressSanitizer` with `detect_stack_use_after_return` (the default on
//! Linux), locals whose address is taken live on a "fake stack" on the
//! heap, in regions of 64 KiB and more by the size of the frame, and their
//! addresses say nothing of the depth: a recursion seemed deep at once, and
//! each of 60 000 values of a collection started a thread (13 s for 11
//! bytes of input). When a step is more than [`FIRST`] away from the one
//! around it, which on a real stack it never is, the thread counts steps
//! instead, as if each took [`STEP`].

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
    /// What a step is taken to take of the stack where addresses do not
    /// measure it: 32 steps of the first thread, 6144 of a thread of its
    /// own.
    pub(super) const STEP: usize = 2 << 10;

    /// The recursion of a thread.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct State {
        /// Where its outermost step is.
        pub(super) base: usize,
        /// What it may take below that.
        pub(super) budget: usize,
        /// How many of its steps are open.
        pub(super) open: u32,
        /// Where its innermost open step is.
        pub(super) last: usize,
        /// Whether the addresses of this thread were found not to be of a
        /// stack, so that steps are counted instead.
        pub(super) counted: bool,
    }

    impl State {
        pub(super) const fn new(budget: usize, counted: bool) -> Self {
            Self {
                base: 0,
                budget,
                open: 0,
                last: 0,
                counted,
            }
        }

        /// A step at `here`: the state inside it, or `Err` with the state to
        /// keep when the step goes on on a thread of its own.
        pub(super) fn step(self, here: usize) -> Result<Self, Self> {
            if self.open == 0 {
                return Ok(Self {
                    base: here,
                    last: here,
                    open: 1,
                    ..self
                });
            }
            // On a stack, a step is near the one around it: below it, or in
            // the same frame when the two are inlined into one. A step of
            // more than `FIRST` is taken as not of a stack.
            let counted = self.counted || here.abs_diff(self.last) > FIRST;
            let deep = if counted {
                let most = u32::try_from(self.budget / STEP).unwrap_or(u32::MAX);
                self.open >= most
            } else {
                self.base.saturating_sub(here) > self.budget
            };
            if deep {
                return Err(Self { counted, ..self });
            }
            Ok(Self {
                open: self.open + 1,
                last: here,
                counted,
                ..self
            })
        }

        /// The state once a step that started from `self` has ended in
        /// `inner`: as before it, but for what was found of the addresses.
        pub(super) fn closed(self, inner: Self) -> Self {
            Self {
                counted: self.counted || inner.counted,
                ..self
            }
        }
    }

    thread_local! {
        /// The recursion of the thread.
        pub(super) static STACK: Cell<State> = const { Cell::new(State::new(FIRST, false)) };
    }

    /// Closes a step, however it ends.
    struct Step(State);

    impl Drop for Step {
        fn drop(&mut self) {
            STACK.with(|s| s.set(self.0.closed(s.get())));
        }
    }

    pub(crate) fn deeper<R: Send>(f: impl FnOnce() -> R + Send) -> R {
        let mark = 0_u8;
        let here = core::ptr::from_ref(&mark) as usize;
        let before = STACK.get();
        match before.step(here) {
            Ok(inner) => {
                STACK.set(inner);
                let _step = Step(before);
                f()
            }
            Err(kept) => {
                STACK.set(kept);
                hop(kept.counted, f)
            }
        }
    }

    /// Runs `f` on a thread of a stack of its own, which counts steps if
    /// this one does.
    #[cold]
    fn hop<R: Send>(counted: bool, f: impl FnOnce() -> R + Send) -> R {
        let slot = Mutex::new(Some(f));
        let ran = std::thread::scope(|s| {
            let spawned = std::thread::Builder::new()
                .name("rhizoid-deep".to_owned())
                .stack_size(HOP_STACK)
                .spawn_scoped(s, || {
                    STACK.set(State::new(HOP_BUDGET, counted));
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
    use super::native::{FIRST, HOP_BUDGET, STACK, STEP, State};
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
            let deepest = down(20_000).0;
            // A real stack is measured by its addresses.
            assert!(!STACK.get().counted);
            deepest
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

    /// Under `AddressSanitizer`'s fake stack, the frames of a collection's
    /// values were in a region 32 MiB below that of the step around them:
    /// each value went on on a thread of its own (60 000 threads, 13 s).
    /// Such steps are counted instead, and only a recursion as deep as
    /// `FIRST / STEP` steps goes on on a thread of its own.
    #[test]
    fn addresses_that_are_not_of_a_stack_are_counted() {
        let region = 8 << 20;
        let outer = State::new(FIRST, false)
            .step(5 * region + 64)
            .expect("the first step stays");
        let mut state = outer;
        let mut hops = 0;
        for i in 0..60_000_usize {
            match state.step(region + (i % 1024) * 64) {
                Ok(inner) => state = state.closed(inner),
                Err(kept) => {
                    hops += 1;
                    state = kept;
                }
            }
        }
        assert_eq!(hops, 0);
        assert!(state.counted);
        assert_eq!(state.open, 1);
        let mut steps = 0;
        while let Ok(inner) = state.step(region) {
            state = inner;
            steps += 1;
        }
        assert_eq!(steps, FIRST / STEP - 1);
        // On a stack, steps near each other are measured, not counted.
        let mut real = State::new(FIRST, false).step(1 << 30).expect("first");
        while let Ok(inner) = real.step(real.last - 1000) {
            real = inner;
        }
        assert!(!real.counted);
        assert_eq!(real.base - real.last, 65_000);
    }
}
