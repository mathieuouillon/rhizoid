//! The thread a corrupted-file proptest runs each case on, and the options
//! it reads with.

/// The stack each case runs on: far below a test thread's 2 MiB, so that a
/// recursion with no bound, or a frame too large for the 64 KiB a recursion
/// takes before it moves to a thread of its own, overflows here on every
/// run, not once in a while on CI.
const SMALL_STACK: usize = 256 << 10;

/// The options a case reads with: a thread this small does not hold the
/// 256 KiB a recursion takes of the caller's thread without threads of its
/// own, so it asks for them (`ReadOptions::deep_threads`).
pub(crate) fn options() -> rhizoid_io::ReadOptions {
    rhizoid_io::ReadOptions::new().deep_threads(true)
}

/// Runs `f` on a thread of a small stack, named `name` (the case's input).
///
/// A panic in `f` is the caller's, its message kept, so proptest shrinks
/// and records the input as for any failure. An overflow aborts the
/// process instead: proptest neither shrinks nor records it, and the abort
/// message, which names the thread, is all that says which input it was.
pub(crate) fn on_small_stack<R: Send + 'static>(
    name: String,
    f: impl FnOnce() -> R + Send + 'static,
) -> R {
    std::thread::Builder::new()
        .name(name)
        .stack_size(SMALL_STACK)
        .spawn(f)
        .expect("spawn")
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e))
}
