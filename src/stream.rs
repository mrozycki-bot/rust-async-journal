//! The `Entries` stream and the stream step it shares with `Follow` (PLAN.md 2.4).

use std::ffi::CString;
use std::fmt;
use std::pin::Pin;
use std::task::{ready, Context, Poll};

use futures_core::stream::FusedStream;
use futures_core::Stream;

use crate::entry::EntryRef;
use crate::error::{Error, Result};
use crate::journal::Journal;

/// What the error rule of PLAN.md A10 decides after a read error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Yield the error and go on.
    Continue,
    /// Yield the error, then end the stream.
    End,
}

/// The error rule (DESIGN.md D12, PLAN.md A10): a stream continues after a read error only
/// if the read position moved.
///
/// After a read error, the stream records the position. If the next item would again be a
/// read error, with no entry yielded in between and the same position, the stream yields it
/// and ends. `P` is the position: for a real journal the cursor of the current entry, or
/// "no current entry".
#[derive(Debug)]
pub(crate) struct ErrorRule<P> {
    /// The position at the last read error, if no entry was yielded since.
    last_error: Option<P>,
}

impl<P: PartialEq> ErrorRule<P> {
    pub(crate) fn new() -> Self {
        ErrorRule { last_error: None }
    }

    /// An entry was yielded: the position moved, and the rule starts over.
    pub(crate) fn entry(&mut self) {
        self.last_error = None;
    }

    /// A read error happened. `position` is called to find out where the read position is;
    /// it is called only here, on the error path.
    pub(crate) fn error(&mut self, position: impl FnOnce() -> P) -> Verdict {
        let now = position();
        let same = self.last_error.as_ref() == Some(&now);
        self.last_error = Some(now);
        if same {
            Verdict::End
        } else {
            Verdict::Continue
        }
    }
}

/// What one step of a stream produced.
#[derive(Debug)]
pub(crate) enum Step<T> {
    /// An item for the consumer: what the closure returned for an entry, or an error to
    /// report (a libsystemd error, or the error that ends the stream).
    Item(Result<T>),
    /// `sd_journal_next` found no entry: the current end of the data. `Entries` ends here;
    /// `Follow` waits for more.
    CaughtUp,
    /// The stream ended earlier (the error rule, or `end()`): nothing more to yield.
    Ended,
}

/// The state that `Entries` and `Follow` share: the journal, and everything the step
/// function needs between two polls.
pub(crate) struct Core {
    pub(crate) journal: Journal,
    /// Whether the seek that `seek()` only started was finished (PLAN.md 2.4, step 2).
    started: bool,
    /// The journal is positioned on an entry that has not been delivered yet (the end of a
    /// monotonic seek), so the next step delivers it instead of calling `next`.
    positioned: bool,
    ended: bool,
    rule: ErrorRule<Option<CString>>,
}

impl fmt::Debug for Core {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Core")
            .field("started", &self.started)
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

impl Core {
    pub(crate) fn new(journal: Journal) -> Self {
        Core {
            journal,
            started: false,
            positioned: false,
            ended: false,
            rule: ErrorRule::new(),
        }
    }

    /// Whether the stream has ended and will yield nothing more.
    pub(crate) fn is_ended(&self) -> bool {
        self.ended
    }

    /// Marks the stream as ended.
    pub(crate) fn end(&mut self) {
        self.ended = true;
    }

    /// A read error from libsystemd (from `sd_journal_next`, the seek that starts the
    /// stream, `sd_journal_process` or creating the watch): the item to yield, and the
    /// stream ends if the error rule says so (PLAN.md A10).
    pub(crate) fn read_error<T>(&mut self, error: Error) -> Step<T> {
        let journal = &self.journal;
        if self.rule.error(|| journal.position()) == Verdict::End {
            self.ended = true;
        }
        Step::Item(Err(error))
    }

    /// Steps 2 and 3 of PLAN.md 2.4: finish the pending seek on the first call, then
    /// `sd_journal_next`, and run `f` on the entry it moved to.
    ///
    /// Everything happens inside this one call, so a stream that is dropped between two
    /// polls never loses an entry.
    pub(crate) fn step<T, F>(&mut self, f: &mut F) -> Step<T>
    where
        F: FnMut(&mut EntryRef<'_>) -> Result<T>,
    {
        if self.ended {
            return Step::Ended;
        }
        if !self.started {
            match self.journal.finish_pending_seek() {
                Ok(positioned) => {
                    self.started = true;
                    self.positioned = positioned;
                }
                // The seek stays pending, so the next step tries again; the error rule ends
                // the stream if it keeps failing at the same position.
                Err(error) => return self.read_error(error),
            }
        }
        let moved = if self.positioned {
            self.positioned = false;
            true
        } else {
            match self.journal.next() {
                Ok(moved) => moved,
                Err(error) => return self.read_error(error),
            }
        };
        if !moved {
            return Step::CaughtUp;
        }
        self.rule.entry();
        let mut entry = self.journal.entry();
        Step::Item(f(&mut entry))
    }
}

/// A stream of the entries of a journal, from its current position to the current end of
/// its data. Made by [`Journal::entries`].
///
/// It implements `futures::Stream<Item = Result<T>>`, where `T` is what the closure returns.
/// It is `Unpin` whatever the closure is, so `StreamExt::next()` works on it directly, and
/// it implements `FusedStream`: once it has ended, it keeps returning `None`.
///
/// It needs no Tokio runtime. `next()` is cancel-safe: advancing the read position and
/// running the closure both happen inside one poll, so dropping a pending `next()` future
/// never loses an entry.
pub struct Entries<F> {
    core: Core,
    f: F,
}

// Nothing in `Entries` is pin-projected: the closure is only ever called through `&mut`, and
// no field is borrowed from another. `Pin<&mut Entries<F>>` can therefore always be turned
// into `&mut Entries<F>`, whether or not `F` is `Unpin`.
impl<F> Unpin for Entries<F> {}

impl<F> fmt::Debug for Entries<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entries")
            .field("core", &self.core)
            .finish_non_exhaustive()
    }
}

impl<F> Entries<F> {
    pub(crate) fn new(journal: Journal, f: F) -> Self {
        Entries {
            core: Core::new(journal),
            f,
        }
    }
}

impl<T, F> Stream for Entries<F>
where
    F: FnMut(&mut EntryRef<'_>) -> Result<T>,
{
    type Item = Result<T>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.core.is_ended() {
            return Poll::Ready(None);
        }
        // Takes part in Tokio's per-task budget. If the budget is used up, nothing has been
        // read (cancel-safe), and the task is woken at once. Outside a Tokio runtime this
        // is always `Ready`.
        let coop = ready!(tokio::task::coop::poll_proceed(cx));
        match this.core.step(&mut this.f) {
            Step::Item(item) => {
                coop.made_progress();
                Poll::Ready(Some(item))
            }
            Step::CaughtUp => {
                this.core.end();
                Poll::Ready(None)
            }
            Step::Ended => Poll::Ready(None),
        }
    }
}

impl<T, F> FusedStream for Entries<F>
where
    F: FnMut(&mut EntryRef<'_>) -> Result<T>,
{
    fn is_terminated(&self) -> bool {
        self.core.is_ended()
    }
}

#[cfg(test)]
// Tests use plain arithmetic; clippy has no test exemption for this lint, so the library
// denies it in src/lib.rs and the test modules allow it (CONTRIBUTING.md section 3).
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use std::marker::PhantomPinned;

    use super::*;

    /// One event of a scripted read: a read error at a position, or an entry.
    #[derive(Debug, Clone, Copy)]
    enum Event {
        Error(Option<u32>),
        Entry,
    }

    /// Plays a script through the rule, like a stream would, and returns the verdict of
    /// every error (in order). Stops at the first `End`, as a stream does.
    fn play(script: &[Event]) -> Vec<Verdict> {
        let mut rule = ErrorRule::new();
        let mut verdicts = Vec::new();
        for event in script {
            match *event {
                Event::Entry => rule.entry(),
                Event::Error(position) => {
                    let verdict = rule.error(|| position);
                    verdicts.push(verdict);
                    if verdict == Verdict::End {
                        break;
                    }
                }
            }
        }
        verdicts
    }

    #[test]
    fn a_first_error_continues() {
        assert_eq!(play(&[Event::Error(None)]), [Verdict::Continue]);
        assert_eq!(play(&[Event::Error(Some(3))]), [Verdict::Continue]);
    }

    #[test]
    fn an_error_at_a_new_position_continues() {
        let script = [
            Event::Error(Some(1)),
            Event::Error(Some(2)),
            Event::Error(None),
            Event::Error(Some(2)),
        ];
        assert_eq!(play(&script), [Verdict::Continue; 4]);
    }

    #[test]
    fn the_same_error_at_the_same_position_ends_the_stream() {
        assert_eq!(
            play(&[Event::Error(Some(5)), Event::Error(Some(5))]),
            [Verdict::Continue, Verdict::End]
        );
        // "No current entry" is a position too: this is what a forked child sees.
        assert_eq!(
            play(&[Event::Error(None), Event::Error(None)]),
            [Verdict::Continue, Verdict::End]
        );
    }

    #[test]
    fn an_entry_in_between_resets_the_rule() {
        let script = [
            Event::Error(Some(5)),
            Event::Entry,
            Event::Error(Some(5)),
            Event::Entry,
            Event::Error(Some(5)),
            Event::Error(Some(5)),
        ];
        assert_eq!(
            play(&script),
            [
                Verdict::Continue,
                Verdict::Continue,
                Verdict::Continue,
                Verdict::End
            ]
        );
    }

    #[test]
    fn an_error_at_a_different_position_in_between_does_not_end_the_stream() {
        // 5, 6, 5: the last differs from the one just before it, so the stream goes on.
        let script = [
            Event::Error(Some(5)),
            Event::Error(Some(6)),
            Event::Error(Some(5)),
        ];
        assert_eq!(play(&script), [Verdict::Continue; 3]);
    }

    #[test]
    fn the_position_is_only_computed_after_an_error() {
        let mut rule: ErrorRule<u32> = ErrorRule::new();
        let mut computed = 0;
        rule.entry();
        rule.entry();
        assert_eq!(computed, 0);
        rule.error(|| {
            computed += 1;
            7
        });
        assert_eq!(computed, 1);
    }

    fn assert_send<T: Send>() {}

    fn assert_unpin<T: Unpin>() {}

    #[test]
    fn entries_is_send_when_the_closure_is_and_always_unpin() {
        assert_send::<Entries<fn(&mut EntryRef<'_>) -> Result<u8>>>();
        assert_unpin::<Entries<fn(&mut EntryRef<'_>) -> Result<u8>>>();
        // Unpin whatever the closure is, even one that is not.
        assert_unpin::<Entries<PhantomPinned>>();
        static_assertions::assert_not_impl_any!(Entries<std::rc::Rc<u8>>: Send);
        static_assertions::assert_not_impl_any!(Entries<fn(&mut EntryRef<'_>) -> Result<u8>>: Sync);
    }

    #[test]
    fn entries_is_a_fused_stream_with_the_item_type_of_the_closure() {
        fn is_stream<S: Stream<Item = Result<u8>> + FusedStream + Unpin>() {}
        is_stream::<Entries<fn(&mut EntryRef<'_>) -> Result<u8>>>();
    }
}
