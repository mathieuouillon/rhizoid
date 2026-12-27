//! Room on the stack for objects nested hundreds deep (a geometry's
//! volumes, nodes, volumes, …), without `unsafe` and without a C
//! toolchain. Unless the caller asked for threads ([`Deep`], an
//! operation's `deep_threads` option), a recursion may take [`OWN`] of the
//! stack of the thread it started on, the caller's, and past that stops
//! with an error. If the caller asked, once it has taken [`FIRST`] of that
//! stack, it goes on on a thread of its own, with a stack of
//! [`HOP_STACK`]; and so on, past [`HOP_BUDGET`] of that one. Stacks grow
//! down on every target this runs on. On `wasm32`, which has no threads,
//! the depth limit is lower instead, and the option does nothing.
//!
//! A thread is started for a step, not for a depth: each value of a
//! collection at the depth where a recursion goes on on a thread of its own
//! starts one, and ends it. The values are as many as the file has, and a
//! file of 14 bytes made 60 000 (120 000 threads, 6.3 s under
//! `AddressSanitizer` on an Apple M4 Pro and past 10 s on the nightly's
//! runner, 2026-12-11; about 20 µs a thread natively). So a recursion of a
//! read, one object, may start at most
//! [`ReadLimits::max_deep_threads`](crate::ReadLimits::max_deep_threads)
//! threads, including those its threads start, and past that stops with
//! an error that names the limit. Only threads started count: with none to
//! be had, a step goes on where it is. Writes, and walks of what was read,
//! have no limit: what they handle is in memory already.
//!
//! What a recursion has taken is measured by the address of a local. Under
//! `AddressSanitizer` with `detect_stack_use_after_return` (the default on
//! Linux), locals whose address is taken live on a "fake stack" on the
//! heap, in regions of 64 KiB or more, one for each size of frame, and
//! their addresses say nothing of the depth: a recursion seemed deep at
//! once, and each of 60 000 values of a collection started a thread (13 s
//! for 11 bytes of input on the nightly's Linux runner, 2026-12-09). Two
//! things a real stack never shows are proof: a step more than [`FIRST`]
//! above the one around it (a step is below it, or in the same frame when
//! the two are inlined into one), and two steps of one step more than
//! [`FIRST`] apart (each is where its frame ends, give or take the frames
//! between). The thread then counts steps instead, as if each took
//! [`STEP`] (`OWN_STEP` when it may not go on on a thread of its own), and
//! so do a thread a recursion goes on on and, once it returns, the thread
//! it came from. A step far below the one around it is no proof, as a
//! frame may be large: it is measured; but when the caller did not ask for
//! threads, a step more than [`OWN`] below it is proof, as the fake stack's
//! regions are that far apart and no frame of rhizoid's is that large.

#[cfg(not(target_arch = "wasm32"))]
use crate::core::error::Error;
use crate::core::error::Result;

/// Whether a recursion that has taken the room of the caller's thread
/// goes on on threads of rhizoid's own: the `deep_threads` option of the
/// operation it is part of, and which option that is, for the error that
/// stops it when it is off; and, for a read, how many threads it may start.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(
    target_arch = "wasm32",
    allow(
        dead_code,
        reason = "`wasm32` has no threads: the option does nothing there"
    )
)]
pub(crate) struct Deep {
    threads: bool,
    /// The option set, as `ReadOptions::deep_threads(true)`.
    option: &'static str,
    /// What the operation does to objects: "read", "write", "handle".
    verb: &'static str,
    /// For an operation that reads, how to raise the limit, for the error
    /// past it: `None` for one that only writes, which has no limit.
    raise: Option<&'static str>,
    /// The most threads one recursion may start, and how to raise it: set
    /// by [`at_most`](Self::at_most) for a read; `None`, no limit.
    limit: Option<(u32, &'static str)>,
}

impl Deep {
    /// Of a read: [`ReadOptions::deep_threads`](crate::ReadOptions::deep_threads).
    pub(crate) const fn read(threads: bool) -> Self {
        Self::of(
            threads,
            ("ReadOptions::deep_threads(true)", "read"),
            Some("set `ReadLimits::max_deep_threads` higher to read it"),
        )
    }

    /// Of a new file: [`WriteOptions::deep_threads`](crate::WriteOptions::deep_threads).
    pub(crate) const fn write(threads: bool) -> Self {
        Self::of(threads, ("WriteOptions::deep_threads(true)", "write"), None)
    }

    /// Of the reads of an update:
    /// [`UpdateOptions::deep_threads`](crate::UpdateOptions::deep_threads).
    pub(crate) const fn update_read(threads: bool) -> Self {
        Self::of(
            threads,
            ("UpdateOptions::deep_threads(true)", "read"),
            Some(
                "an update reads with the default `ReadLimits`, which it cannot change: to go \
                 past it, read the file with `ReadOptions::open` and a higher \
                 `ReadLimits::max_deep_threads`, and write a new file from what it reads",
            ),
        )
    }

    /// Of the writes of an update.
    pub(crate) const fn update_write(threads: bool) -> Self {
        Self::of(
            threads,
            ("UpdateOptions::deep_threads(true)", "write"),
            None,
        )
    }

    /// Of a merge, its reads, walks and writes:
    /// [`MergeOptions::read`](crate::MergeOptions::read).
    pub(crate) const fn merge(threads: bool) -> Self {
        Self::of(
            threads,
            (
                "MergeOptions::read(ReadOptions::new().deep_threads(true))",
                "handle",
            ),
            Some(
                "set `ReadLimits::max_deep_threads` higher in the `ReadOptions` given to \
                 `MergeOptions::read`",
            ),
        )
    }

    /// Of a compaction, its reads, walks and writes:
    /// [`CompactOptions::read`](crate::CompactOptions::read).
    pub(crate) const fn compact(threads: bool) -> Self {
        Self::of(
            threads,
            (
                "CompactOptions::read(ReadOptions::new().deep_threads(true))",
                "handle",
            ),
            Some(
                "set `ReadLimits::max_deep_threads` higher in the `ReadOptions` given to \
                 `CompactOptions::read`",
            ),
        )
    }

    const fn of(
        threads: bool,
        (option, verb): (&'static str, &'static str),
        raise: Option<&'static str>,
    ) -> Self {
        Self {
            threads,
            option,
            verb,
            raise,
            limit: None,
        }
    }

    /// The same, a recursion of a read starting at most `most` threads:
    /// the limit of the read
    /// ([`ReadLimits::max_deep_threads`](crate::ReadLimits::max_deep_threads)).
    /// An operation that only writes has none, whatever `most` is.
    pub(crate) const fn at_most(self, most: u32) -> Self {
        let limit = match self.raise {
            Some(raise) => Some((most, raise)),
            None => None,
        };
        Self { limit, ..self }
    }

    /// The same, with no limit on the threads: for writing what was read,
    /// and walking it, which reads nothing more from the file.
    pub(crate) const fn unlimited(self) -> Self {
        Self {
            limit: None,
            ..self
        }
    }

    /// Whether the option is on.
    pub(crate) const fn threads(self) -> bool {
        self.threads
    }

    /// The error of a recursion past [`OWN`] of the caller's thread, the
    /// option off.
    #[cfg(not(target_arch = "wasm32"))]
    fn too_deep(self) -> Error {
        let Self { option, verb, .. } = self;
        Error::limit_exceeded(format!(
            "objects nest deeper than rhizoid {verb}s on the caller's thread ({} KiB of its \
             stack): set `{option}` to {verb} them on threads of {} MiB of rhizoid's own",
            OWN >> 10,
            HOP_STACK >> 20,
        ))
    }

    /// Whether a recursion that has started `hops` threads may start one
    /// more, else the error that says how to raise the limit.
    #[cfg(not(target_arch = "wasm32"))]
    fn may_start(self, hops: u32) -> Result<()> {
        match self.limit {
            Some((most, raise)) if hops >= most => Err(Error::limit_exceeded(format!(
                "reading this object would start more than {most} `rhizoid-deep` threads, \
                 one for each value of a collection nested past where they start: {raise}"
            ))),
            _ => Ok(()),
        }
    }
}

impl Default for Deep {
    fn default() -> Self {
        Self::read(false)
    }
}

/// What a recursion may take of the stack of the thread it starts on
/// before it goes on on a thread of its own, when the caller asked for
/// threads: a thread of 256 KiB holds it, with its caller and a level past
/// it in a debug build on Windows, whose frames are large.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const FIRST: usize = 64 << 10;
/// What a recursion may take of the stack of the thread it starts on when
/// the caller did not ask for threads: all it gets. A thread of 512 KiB
/// holds it, with its caller: Rust's threads have 2 MiB, a main thread
/// 1 MiB on Windows and 8 MiB elsewhere. [`FIRST`] would not do: a tree's
/// branches and leaves (a `TTree`, its `TObjArray`s, its `TBranch`es,
/// their `TObjArray`s, their `TLeaf`s, their bases) take 70 KiB of it in a
/// debug build, and a small geometry 136 KiB (Apple M4 Pro, 2026-12-11); in
/// a release build, 8 KiB and 27 KiB.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const OWN: usize = 256 << 10;
/// The stack of a thread a recursion goes on on.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const HOP_STACK: usize = 16 << 20;
/// What it may take of it.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const HOP_BUDGET: usize = 12 << 20;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::cell::Cell;
    use std::sync::Mutex;

    use super::{Deep, FIRST, HOP_BUDGET, HOP_STACK, OWN, Result};

    /// What a step is taken to take of the stack where addresses do not
    /// measure it, when it may go on on a thread of its own: 32 steps of
    /// [`FIRST`] on the caller's thread, 6144 of a thread of its own.
    pub(super) const STEP: usize = 2 << 10;
    /// The same, when it may not: 32 steps of [`OWN`], all it gets. More
    /// than [`STEP`]: with no thread to go on on, a step is taken to take
    /// what it does in a debug build, where a tree's branches took 8 steps
    /// and 70 KiB, a small geometry 15 steps and 136 KiB (9 KiB a step;
    /// Apple M4 Pro, 2026-12-11). 32 steps hold those twice over.
    pub(super) const OWN_STEP: usize = 8 << 10;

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
        /// Where the first step inside the innermost open one was, if one
        /// was taken: 0 if none.
        pub(super) first: usize,
        /// Whether the addresses of this thread were found not to be of a
        /// stack, so that steps are counted instead.
        pub(super) counted: bool,
        /// How many threads the recursion has started, on this thread and
        /// on those it went on on.
        pub(super) hops: u32,
        /// Whether this is a thread a recursion went on on: its count goes
        /// on from the thread it came from, rather than from 0.
        pub(super) hopped: bool,
    }

    impl State {
        pub(super) const fn new(budget: usize, counted: bool) -> Self {
            Self {
                base: 0,
                budget,
                open: 0,
                last: 0,
                first: 0,
                counted,
                hops: 0,
                hopped: false,
            }
        }

        /// The state of a thread a recursion goes on on, which has started
        /// `hops` threads so far.
        pub(super) const fn hopped(counted: bool, hops: u32) -> Self {
            Self {
                hops,
                hopped: true,
                ..Self::new(HOP_BUDGET, counted)
            }
        }

        /// A step at `here`: the state inside it, or `Err` with the state to
        /// keep when the step goes on on a thread of its own, or stops.
        /// Counted, each step is taken to take `unit`.
        pub(super) fn step(self, here: usize, unit: usize) -> Result<Self, Self> {
            if self.open == 0 {
                return Ok(Self {
                    base: here,
                    last: here,
                    open: 1,
                    // A new recursion has started no thread yet; on a thread
                    // a recursion went on on, it is that one, going on.
                    hops: if self.hopped { self.hops } else { 0 },
                    // `first` is 0 between recursions: `closed` keeps it so.
                    ..self
                });
            }
            // On a stack, a step is below the one around it, or in the same
            // frame when the two are inlined into one: never far above it.
            // And the steps one step takes, one after the other, are where
            // its frame ends, give or take the frames between: never far
            // from each other.
            let counted = self.counted
                || here.saturating_sub(self.last) > FIRST
                || (self.first != 0 && here.abs_diff(self.first) > FIRST);
            let deep = if counted {
                let most = u32::try_from(self.budget / unit).unwrap_or(u32::MAX);
                self.open >= most
            } else {
                self.base.saturating_sub(here) > self.budget
            };
            let first = if self.first == 0 { here } else { self.first };
            if deep {
                return Err(Self {
                    first,
                    counted,
                    ..self
                });
            }
            Ok(Self {
                open: self.open.saturating_add(1),
                last: here,
                first: 0,
                counted,
                ..self
            })
        }

        /// The state once a step that started from `self` has ended in
        /// `inner`: as before it, but for what was found of the addresses,
        /// where the step was, and the threads it started.
        pub(super) fn closed(self, inner: Self) -> Self {
            let first = if self.first == 0 && self.open > 0 {
                inner.last
            } else {
                self.first
            };
            Self {
                counted: self.counted || inner.counted,
                first,
                hops: inner.hops,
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

    /// Runs `f`, a step of a recursion: where it is, or, past the room
    /// of this thread, on a thread of its own if `deep` says so, else not
    /// at all (the error of [`Deep`]).
    pub(crate) fn deeper<R: Send>(deep: Deep, f: impl FnOnce() -> Result<R> + Send) -> Result<R> {
        let mark = 0_u8;
        deeper_at(core::ptr::from_ref(&mark) as usize, deep, f)
    }

    /// [`deeper`], at the address `here`: what tests make up.
    pub(super) fn deeper_at<R: Send>(
        here: usize,
        deep: Deep,
        f: impl FnOnce() -> Result<R> + Send,
    ) -> Result<R> {
        let before = STACK.get();
        // Not asked for threads, a recursion has all the room it may take
        // of the caller's thread; asked, it leaves it early. (A thread of
        // rhizoid's own has more: never less.)
        let (budget, unit) = if deep.threads() {
            (before.budget, STEP)
        } else {
            (before.budget.max(OWN), OWN_STEP)
        };
        // Not asked for threads, a step more than all that room below the
        // one around it is taken as proof of a fake stack: under
        // `AddressSanitizer`, the frames of each size are in a region of
        // their own, and a step whose frame is of another size than the one
        // around it is regions away (1.4 MiB below it, 2026-12-09). Asked
        // for threads, such a step goes on on a thread of its own, which
        // measures afresh; with none, it would stop the shallowest read. No
        // frame of rhizoid's comes near 256 KiB (9 KiB a step in a debug
        // build); one that large (a decoder's) is taken so too, and what
        // follows is counted, [`OWN_STEP`] a step: 32 steps at most.
        let fake = !deep.threads() && before.open > 0 && before.last.saturating_sub(here) > OWN;
        let measured = State {
            budget,
            counted: before.counted || fake,
            ..before
        };
        match measured.step(here, unit) {
            Ok(inner) => {
                STACK.set(inner);
                let _step = Step(before);
                f()
            }
            // On the caller's thread, the room it has is all a recursion
            // gets: a thread is started only when the caller asked.
            Err(kept) if !deep.threads() => {
                STACK.set(kept);
                Err(deep.too_deep())
            }
            Err(kept) => {
                STACK.set(kept);
                // Each value of a collection where a recursion goes on on
                // a thread of its own starts one: as many as the file has
                // values, unless they are counted.
                deep.may_start(kept.hops)?;
                let (out, counted, hops) = hop(kept.counted, kept.hops, f);
                // What the other thread found of the addresses holds here:
                // the same sanitizer runs on both. And the threads it
                // started are this recursion's.
                STACK.set(State {
                    counted: kept.counted || counted,
                    hops,
                    ..kept
                });
                out
            }
        }
    }

    /// Runs `f` on a thread of a stack of its own, which counts steps if
    /// this one does, and counts itself among the threads the recursion
    /// has started, `hops` before it; whether it counted steps in the end,
    /// and the threads the recursion has started then.
    #[cold]
    fn hop<R: Send>(counted: bool, hops: u32, f: impl FnOnce() -> R + Send) -> (R, bool, u32) {
        let slot = Mutex::new(Some(f));
        let ran = std::thread::scope(|s| {
            let spawned = std::thread::Builder::new()
                .name("rhizoid-deep".to_owned())
                .stack_size(HOP_STACK)
                .spawn_scoped(s, || {
                    STACK.set(State::hopped(counted, hops.saturating_add(1)));
                    let f = slot.lock().ok().and_then(|mut f| f.take());
                    f.map(|f| {
                        let out = f();
                        let after = STACK.get();
                        (out, after.counted, after.hops)
                    })
                });
            match spawned {
                Ok(h) => h.join().unwrap_or_else(|p| std::panic::resume_unwind(p)),
                Err(_) => None,
            }
        });
        // No thread to be had (out of threads or memory): here, then, as
        // deep as the stack goes; a stack too small overflows. No thread
        // was started, so none is counted: each step deeper tries again,
        // and counts the thread if it gets one.
        ran.unwrap_or_else(|| {
            let f = slot.into_inner().ok().flatten();
            f.map_or_else(
                || unreachable!("run once"),
                |f| {
                    let out = f();
                    (out, counted, STACK.get().hops)
                },
            )
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::deeper;

/// Runs `f`, which recurses: on `wasm32`, which has no threads, as it is,
/// whatever `deep` says (the depth limit is lower instead).
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn deeper<R: Send>(_deep: Deep, f: impl FnOnce() -> Result<R> + Send) -> Result<R> {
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

/// Runs `f` on this thread as under `AddressSanitizer`'s fake stack: its
/// steps counted, not measured. Then the thread measures them again. For
/// the tests of the fuzz targets' inputs.
#[cfg(all(test, feature = "_fuzz", not(target_arch = "wasm32")))]
pub(crate) fn counting_steps<R>(f: impl FnOnce() -> R) -> R {
    use native::{STACK, State};

    STACK.set(State::new(FIRST, true));
    let out = f();
    STACK.set(State::new(FIRST, false));
    out
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::native::{OWN_STEP, STACK, STEP, State};
    use super::*;
    use crate::core::error::ErrorKind;

    /// Threads asked for, and not.
    const ON: Deep = Deep::read(true);
    const OFF: Deep = Deep::read(false);

    /// `n` levels deep, each step with `deep`; the deepest level, where its
    /// last frame is, and the threads the levels ran on.
    fn down(n: u32, deep: Deep, threads: &mut Vec<std::thread::ThreadId>) -> Result<(u32, usize)> {
        let id = std::thread::current().id();
        if threads.last() != Some(&id) {
            threads.push(id);
        }
        if n == 0 {
            let mark = 0_u8;
            return Ok((0, core::ptr::from_ref(&mark) as usize));
        }
        // A frame of some size, as the decoder's are: kept in memory, or a
        // release build keeps none of it.
        let pad = [n; 512];
        std::hint::black_box(&pad);
        let (deepest, at) = deeper(deep, || down(n - 1, deep, threads))?;
        Ok((deepest.max(pad[usize::try_from(n).unwrap_or(0) % 512]), at))
    }

    /// Asked for, a recursion far deeper than a small thread's stack goes
    /// on on threads of their own; one that is not stays where it is.
    #[test]
    fn deep_recursions_hop_to_threads_of_their_own() {
        let (run, threads) = on_small_stack(|| {
            let here = std::thread::current().id();
            let shallow = deeper(ON, || Ok(std::thread::current().id())).expect("shallow");
            assert_eq!(shallow, here);
            let mut threads = Vec::new();
            let deepest = down(20_000, ON, &mut threads).expect("deep").0;
            // A real stack is measured by its addresses (under
            // `AddressSanitizer`'s fake stack, it is counted instead).
            assert!(!STACK.get().counted);
            (deepest, threads)
        });
        assert_eq!(run, 20_000);
        assert!(threads.len() > 1, "{threads:?}");
        const { assert!(FIRST < OWN && OWN < HOP_BUDGET) };
    }

    /// Not asked for, a recursion deeper than the room of the caller's
    /// thread stops there, with an error that names the option, and no
    /// thread is started; it goes past [`FIRST`] first, on a thread of
    /// 1 MiB, which holds [`OWN`]. The thread then goes on as before.
    #[test]
    fn without_threads_a_deep_recursion_stops_on_the_callers_thread() {
        let (e, threads, after) = std::thread::Builder::new()
            .name("rhizoid-test-1-mib".to_owned())
            .stack_size(1 << 20)
            .spawn(|| {
                let mut threads = Vec::new();
                let e = down(20_000, OFF, &mut threads).expect_err("too deep");
                assert_eq!(STACK.get().open, 0);
                assert_eq!(STACK.get().budget, FIRST);
                let (n, at) = down(40, OFF, &mut Vec::new()).expect("past `FIRST`");
                let mark = 0_u8;
                let past = (core::ptr::from_ref(&mark) as usize).saturating_sub(at);
                (e, threads, (n, past))
            })
            .expect("spawn")
            .join()
            .unwrap_or_else(|e| std::panic::resume_unwind(e));
        assert_eq!(e.kind(), ErrorKind::LimitExceeded);
        let message = e.to_string();
        assert!(
            message.contains("rhizoid reads on the caller's thread (256 KiB of its stack)")
                && message.contains("`ReadOptions::deep_threads(true)`")
                && message.contains("16 MiB"),
            "{message}"
        );
        // Every level on the one thread the recursion started on.
        assert_eq!(threads.len(), 1);
        // 40 levels of 2 KiB and more: past `FIRST`, where it stayed.
        assert_eq!(after.0, 40);
        assert!(after.1 > FIRST, "{}", after.1);
        let write = Deep::write(false).too_deep().to_string();
        assert!(
            write.contains("rhizoid writes")
                && write.contains("`WriteOptions::deep_threads(true)`"),
            "{write}"
        );
        for (deep, words) in [
            (Deep::update_read(false), "rhizoid reads"),
            (Deep::update_write(false), "rhizoid writes"),
        ] {
            let message = deep.too_deep().to_string();
            assert!(
                message.contains(words) && message.contains("`UpdateOptions::deep_threads(true)`"),
                "{message}"
            );
        }
        for (deep, option) in [
            (Deep::merge(false), "MergeOptions"),
            (Deep::compact(false), "CompactOptions"),
        ] {
            let message = deep.too_deep().to_string();
            assert!(
                message.contains("rhizoid handles")
                    && message.contains(&format!(
                        "`{option}::read(ReadOptions::new().deep_threads(true))`"
                    )),
                "{message}"
            );
        }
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
            deeper(ON, || Ok(())).expect("shallow");
            let mark = 0_u8;
            let start = core::ptr::from_ref(&mark) as usize;
            let below = plain_down(start, || deeper(ON, || Ok(std::thread::current().id())));
            assert_eq!(below.expect("on the thread"), here);
        });
    }

    /// Not asked for threads, under `AddressSanitizer`'s fake stack: a
    /// step 1.4 MiB below the one around it (a frame of another size, in
    /// another region), then a collection's values each 1 KiB above the
    /// one before, then objects inside one, as a shallow read makes them.
    /// The first step is proof, not depth: nothing is refused, no thread
    /// started; and steps are counted after it, 32 at most.
    #[test]
    fn without_threads_a_fake_stack_is_no_depth() {
        use std::collections::HashSet;
        use std::sync::Mutex;

        use super::native::deeper_at;

        fn down(levels: &mut usize) -> Result<()> {
            *levels += 1;
            deeper_at(1 << 30, OFF, || down(levels))
        }

        let outer = 64 << 20;
        let threads = Mutex::new(HashSet::new());
        let (n, counted, deepest) = on_small_stack(move || {
            let read = deeper_at(outer, OFF, || {
                let region = outer - (1400 << 10);
                for i in 0..200_usize {
                    deeper_at(region + i * 1024, OFF, || {
                        threads
                            .lock()
                            .expect("lock")
                            .insert(std::thread::current().id());
                        deeper_at(region - (1 << 20), OFF, || {
                            deeper_at(region - (1 << 20) + 512, OFF, || Ok(()))
                        })
                    })?;
                }
                Ok(())
            });
            read.expect("shallow");
            let counted = STACK.get().counted;
            // Counted: as many steps as `OWN` holds, `OWN_STEP` each.
            let mut levels = 0_usize;
            let e = down(&mut levels).expect_err("counted past `OWN`");
            assert_eq!(e.kind(), ErrorKind::LimitExceeded);
            (threads.into_inner().expect("lock").len(), counted, levels)
        });
        assert_eq!(n, 1);
        assert!(counted);
        assert_eq!(deepest, OWN / OWN_STEP + 1);
    }

    /// Not asked for threads, a step exactly `OWN` below the one around it
    /// is measured, as a real stack's: only one further below is proof of a
    /// fake stack.
    #[test]
    fn without_threads_a_step_of_own_is_measured() {
        use super::native::deeper_at;

        let outer = 64 << 20;
        let counted = on_small_stack(move || {
            deeper_at(outer, OFF, || {
                deeper_at(outer - OWN, OFF, || Ok(STACK.get().counted))
            })
        });
        assert!(!counted.expect("room"));
    }

    /// Not asked for threads, frames of more than `OWN` each, one inside
    /// the other: the first is taken as proof of a fake stack, and the
    /// recursion is counted from there, `OWN_STEP` a step; it stops, as
    /// one too deep would, after as many steps as `OWN` holds. Asked, such
    /// a frame is measured, and goes on on a thread of its own.
    #[test]
    fn frames_larger_than_own_stop_without_threads() {
        use super::native::deeper_at;

        fn down(at: usize, levels: &mut usize) -> Result<()> {
            *levels += 1;
            deeper_at(at, OFF, || down(at - OWN - 1, levels))
        }
        let (e, levels) = on_small_stack(|| {
            let mut levels = 0;
            let e = down(1 << 40, &mut levels).expect_err("too deep");
            (e, levels)
        });
        assert_eq!(e.kind(), ErrorKind::LimitExceeded);
        assert_eq!(levels, OWN / OWN_STEP + 1);
        let top = 1 << 30;
        let first = State::new(FIRST, false).step(top, STEP).expect("first");
        let far = first.step(top - OWN - 1, STEP).expect_err("past `FIRST`");
        assert!(!far.counted);
        // Step by step, each 8 KiB below the one before: measured.
        let mut state = State::new(OWN, false).step(top, STEP).expect("first");
        let mut steps = 0;
        while let Ok(inner) = state.step(state.last - (8 << 10), OWN_STEP) {
            state = inner;
            steps += 1;
        }
        assert!(!state.counted);
        assert_eq!(steps, OWN / (8 << 10));
    }

    /// Once a thread counts steps, a recursion goes on on a thread of its
    /// own every `FIRST / STEP` of them. A step exactly `FIRST` above the
    /// one around it, or far below it, is no proof: far below, it is
    /// measured, and goes on on a thread of its own.
    #[test]
    fn counted_steps_and_what_is_proof() {
        let top = 1 << 30;
        let mut state = State::new(FIRST, true).step(top, STEP).expect("first");
        // At most a step more than the count, so that a rule that never
        // hops fails here rather than loops.
        let steps = (0..FIRST / STEP)
            .take_while(|_| state.step(top, STEP).map(|inner| state = inner).is_ok())
            .count();
        assert_eq!(steps, FIRST / STEP - 1);
        assert_eq!(state.open, u32::try_from(FIRST / STEP).expect("small"));
        let first = State::new(FIRST, false).step(top, STEP).expect("first");
        let level = first.step(top + FIRST, STEP).expect("in the budget");
        assert!(!level.counted);
        let above = first.step(top + FIRST + 1, STEP).expect("in the budget");
        assert!(above.counted);
        assert!(first.step(top - FIRST, STEP).is_ok_and(|s| !s.counted));
        let far_below = first
            .step(top - FIRST - 1, STEP)
            .expect_err("past the budget");
        assert!(!far_below.counted);
        // Steps one step takes, far from each other.
        let wide = State::new(HOP_BUDGET, false)
            .step(top, STEP)
            .expect("first");
        let one = wide.step(top - 100, STEP).expect("near");
        let after = wide.closed(one);
        assert_eq!(after.first, top - 100);
        assert!(
            after
                .step(top - 100 - FIRST, STEP)
                .is_ok_and(|s| !s.counted)
        );
        assert!(after.step(top - 99 + FIRST, STEP).is_ok_and(|s| s.counted));
        // On a stack, steps near each other are measured, not counted.
        let mut real = first;
        let steps = (0..100)
            .take_while(|_| {
                real.step(real.last - 1000, STEP)
                    .map(|inner| real = inner)
                    .is_ok()
            })
            .count();
        assert_eq!(steps, 65);
        assert!(!real.counted);
        assert_eq!(real.base - real.last, 65_000);
    }

    /// A frame larger than `FIRST` on a real stack goes on on a thread of
    /// its own, and the thread still measures its addresses.
    #[test]
    #[expect(clippy::large_stack_arrays, reason = "a frame larger than `FIRST`")]
    fn a_large_frame_goes_on_on_a_thread_of_its_own() {
        /// A step, in a frame of its own.
        #[inline(never)]
        fn step() -> Result<(std::thread::ThreadId, bool)> {
            deeper(ON, || {
                Ok((std::thread::current().id(), STACK.get().counted))
            })
        }
        /// A frame of 80 KiB, then a step: neither inlined, so that the
        /// frame is between the two steps in a release build too.
        #[inline(never)]
        fn padded() -> Result<(std::thread::ThreadId, bool)> {
            let pad = [0_u8; 80 << 10];
            std::hint::black_box(&pad);
            let inner = step();
            std::hint::black_box(&pad);
            inner
        }

        on_small_stack(|| {
            let here = std::thread::current().id();
            let (inner, counted) = deeper(ON, padded).expect("ran");
            assert_ne!(inner, here);
            assert!(!counted);
            assert!(!STACK.get().counted);
        });
    }

    /// A value that goes on on a thread of its own finds the proof there
    /// (a step far above the one around it), and the thread it came from
    /// takes it: the values after it stay, though they are all at one
    /// address.
    #[test]
    fn what_a_thread_of_its_own_finds_holds_where_it_came_from() {
        use std::collections::HashSet;
        use std::sync::Mutex;

        use super::native::deeper_at;

        let region = 8 << 20;
        let threads = Mutex::new(HashSet::new());
        let (n, counted) = on_small_stack(move || {
            deeper_at(5 * region, ON, || {
                for _ in 0..50 {
                    deeper_at(region, ON, || {
                        threads
                            .lock()
                            .expect("lock")
                            .insert(std::thread::current().id());
                        deeper_at(2 * region, ON, || deeper_at(3 * region, ON, || Ok(())))
                    })?;
                }
                Ok(())
            })
            .expect("ran");
            (
                threads.into_inner().expect("lock").len(),
                STACK.get().counted,
            )
        });
        assert_eq!((n, counted), (2, true));
    }

    /// The steps of one step are compared with the first of them, not
    /// the one before: 1 KiB apart each, the 66th is proof.
    #[test]
    fn steps_of_one_step_are_compared_with_the_first() {
        let top = 1 << 30;
        let around = State::new(HOP_BUDGET, false)
            .step(top, STEP)
            .expect("first");
        let mut state = around;
        let mut proof = None;
        for i in 0..100 {
            let inner = state
                .step(top - 4096 + i * 1024, STEP)
                .expect("in the budget");
            if inner.counted {
                proof = Some(i);
                break;
            }
            state = state.closed(inner);
            assert_eq!(state.first, top - 4096);
        }
        assert_eq!(proof, Some(FIRST / 1024 + 1));
        // A step's own steps are compared with each other, not with those
        // of the steps around it.
        let child = state.step(top - 8192, STEP).expect("near");
        assert_eq!(child.first, 0);
        let far = child.step(top - 8192 - FIRST, STEP).expect("in the budget");
        assert!(!far.counted);
        // Between recursions, nothing is kept of where their steps were.
        let between = State::new(FIRST, false).closed(around);
        assert_eq!(between.first, 0);
    }

    /// A step that is proof and past the steps counted goes on on a thread
    /// of its own, which counts them.
    #[test]
    fn proof_past_the_count_goes_on_counted() {
        let top = 1 << 30;
        let mut state = State::new(FIRST, false).step(top, STEP).expect("first");
        for _ in 1..FIRST / STEP {
            state = state.step(state.last - 100, STEP).expect("near");
        }
        let kept = state
            .step(top + 2 * FIRST, STEP)
            .expect_err("past the count");
        assert!(kept.counted);
    }

    /// Where the collection of [`values`] is, and its values: past
    /// [`FIRST`] below it. (Written out, so that no mutant of a sum moves
    /// them; the assertions below, which a mutant fails to compile, say
    /// what they are.)
    const TOP: usize = 0x4000_0000;
    const VALUE_AT: usize = 0x3FFE_FFFF;
    const _: () = assert!(VALUE_AT == TOP - FIRST - 1);
    /// Where the steps of [`the_threads_of_threads_of_their_own_add_up`]
    /// that go on on a thread of their own are: past [`HOP_BUDGET`] below
    /// the step around them, at [`TOP`].
    const INSIDE_AT: usize = 0x3F3F_FFFF;
    const _: () = assert!(INSIDE_AT == TOP - HOP_BUDGET - 1);

    /// A collection of `values` values below `top`, each past [`FIRST`]
    /// of it: each goes on on a thread of its own, and runs `value` there.
    fn values(deep: Deep, values: usize, value: impl Fn() -> Result<()> + Sync) -> Result<()> {
        use super::native::deeper_at;

        deeper_at(TOP, deep, || {
            for _ in 0..values {
                deeper_at(VALUE_AT, deep, &value)?;
            }
            Ok(())
        })
    }

    /// Each value of a collection where threads start starts one: as many
    /// as the limit read, one more stops with an error that names it. The
    /// count is the recursion's: kept once it ends, until the next starts.
    #[test]
    fn a_recursion_starts_at_most_the_threads_of_its_limit() {
        let deep = ON.at_most(3);
        let (at, past, hops) = on_small_stack(move || {
            let at = values(deep, 3, || Ok(())).map(|()| STACK.get().hops);
            let past = values(deep, 4, || Ok(()));
            (at, past, STACK.get().hops)
        });
        assert_eq!(at.expect("at the limit"), 3);
        let e = past.expect_err("past the limit");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded);
        assert_eq!(
            e.to_string(),
            "reading this object would start more than 3 `rhizoid-deep` threads, one for \
             each value of a collection nested past where they start: set \
             `ReadLimits::max_deep_threads` higher to read it"
        );
        // The three started, and the one refused not counted.
        assert_eq!(hops, 3);
        // No thread at all, with a limit of 0.
        let none = on_small_stack(move || values(ON.at_most(0), 1, || Ok(())));
        assert_eq!(
            none.expect_err("no thread").kind(),
            ErrorKind::LimitExceeded
        );
    }

    /// Two recursions one after the other on a thread each start as many
    /// threads as the limit: the second starts its count from 0.
    #[test]
    fn each_recursion_counts_its_own_threads() {
        let deep = ON.at_most(5);
        let counts = on_small_stack(move || {
            (0..3)
                .map(|_| values(deep, 5, || Ok(())).map(|()| STACK.get().hops))
                .collect::<Result<Vec<_>>>()
        });
        assert_eq!(counts.expect("each at the limit"), [5, 5, 5]);
    }

    /// The threads a thread of its own starts, and those it starts, are the
    /// recursion's too: each value of the collection starts one, which
    /// starts `inner` more, one inside the other, past [`HOP_BUDGET`] of
    /// each; and they add up, on that thread and on the one it came from.
    #[test]
    fn the_threads_of_threads_of_their_own_add_up() {
        use super::native::deeper_at;

        /// `n` threads, one inside the other, from a thread of its own.
        fn inside(n: u32, deep: Deep) -> Result<()> {
            if n == 0 {
                return Ok(());
            }
            deeper_at(TOP, deep, || {
                deeper_at(INSIDE_AT, deep, || inside(n - 1, deep))
            })
        }
        // Three values, each 1 thread and 2 inside it: 9 threads.
        let run = |most: u32| {
            on_small_stack(move || {
                let deep = ON.at_most(most);
                let seen = std::sync::Mutex::new(Vec::new());
                let read = values(deep, 3, || {
                    seen.lock().expect("lock").push(STACK.get().hops);
                    inside(2, deep)
                });
                let seen = seen.into_inner().expect("lock");
                read.map(|()| (STACK.get().hops, seen))
            })
        };
        let (hops, seen) = run(9).expect("at the limit");
        assert_eq!(hops, 9);
        // What each value's thread had started when it began.
        assert_eq!(seen, [1, 4, 7]);
        let e = run(8).expect_err("past the limit");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded);
        assert!(
            e.to_string().contains("more than 8 `rhizoid-deep` threads"),
            "{e}"
        );
    }

    /// The limit and what to do past it, as each operation names them;
    /// writes have none, nor does what is walked once read.
    #[test]
    fn the_limit_says_how_to_raise_it() {
        let past = |deep: Deep| deep.may_start(7).expect_err("past").to_string();
        let start = "reading this object would start more than 7 `rhizoid-deep` threads, one \
                     for each value of a collection nested past where they start: ";
        for (deep, raise) in [
            (
                Deep::read(true),
                "set `ReadLimits::max_deep_threads` higher to read it",
            ),
            (
                Deep::merge(true),
                "set `ReadLimits::max_deep_threads` higher in the `ReadOptions` given to \
                 `MergeOptions::read`",
            ),
            (
                Deep::compact(true),
                "set `ReadLimits::max_deep_threads` higher in the `ReadOptions` given to \
                 `CompactOptions::read`",
            ),
            (
                Deep::update_read(true),
                "an update reads with the default `ReadLimits`, which it cannot change: to go \
                 past it, read the file with `ReadOptions::open` and a higher \
                 `ReadLimits::max_deep_threads`, and write a new file from what it reads",
            ),
        ] {
            assert_eq!(past(deep.at_most(7)), format!("{start}{raise}"));
            assert!(deep.at_most(7).may_start(6).is_ok());
            assert!(deep.at_most(7).unlimited().may_start(7).is_ok());
            assert!(deep.may_start(u32::MAX).is_ok());
        }
        for deep in [Deep::write(true), Deep::update_write(true)] {
            assert!(deep.at_most(0).may_start(u32::MAX).is_ok());
        }
    }

    /// A step too deep keeps where the first step inside the open one was:
    /// itself, if none was taken before it, else the one before.
    #[test]
    fn a_step_too_deep_keeps_where_the_first_was() {
        let top = 1 << 20;
        let open = State {
            base: top,
            budget: 1000,
            open: 1,
            last: top,
            first: 0,
            counted: false,
            hops: 0,
            hopped: false,
        };
        let here = top - 2000;
        let kept = open.step(here, 8).expect_err("too deep");
        assert_eq!(kept.first, here);
        let again = kept.step(here - 10, 8).expect_err("too deep");
        assert_eq!(again.first, here);
    }
}
