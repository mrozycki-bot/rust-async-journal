//! The `Entries` stream and the stream step it shares with `Follow` (PLAN.md 2.4).

use std::ffi::CString;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::task::{ready, Context, Poll};
use std::time::Duration;

use futures_core::stream::FusedStream;
use futures_core::Stream;
use tokio::time::{Instant, Sleep};

use crate::entry::EntryRef;
use crate::error::{Error, Result};
use crate::journal::{Journal, Resume};
use crate::sys::{self, JournalWatch};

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
    /// `Follow` only: where to re-seek to after a wake-up that found nothing (see
    /// [`Core::step_after_wake`]).
    resume: Resume,
    /// An entry has been delivered since `resume` was last brought up to date.
    moved_on: bool,
    /// Set by a re-seek to `Resume::After(cursor)`: the first entry read may be the one with
    /// this cursor, which has been delivered already, and is skipped.
    skip: Option<CString>,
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
            resume: Resume::Head,
            moved_on: false,
            skip: None,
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
    /// stream, `sd_journal_process` or creating the watch): the error to yield, after the
    /// error rule has decided whether the stream ends after it (PLAN.md A10).
    pub(crate) fn read_error<T>(&mut self, error: Error) -> Result<T> {
        let journal = &self.journal;
        if self.rule.error(|| journal.position()) == Verdict::End {
            self.ended = true;
        }
        Err(error)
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
                Ok(started) => {
                    self.started = true;
                    self.positioned = started.positioned;
                    self.resume = started.resume;
                }
                // The seek stays pending, so the next step tries again; the error rule ends
                // the stream if it keeps failing at the same position.
                Err(error) => return Step::Item(self.read_error(error)),
            }
        }
        let moved = if self.positioned {
            self.positioned = false;
            true
        } else {
            match self.advance() {
                Ok(moved) => moved,
                Err(error) => return Step::Item(self.read_error(error)),
            }
        };
        if !moved {
            return Step::CaughtUp;
        }
        self.rule.entry();
        self.moved_on = true;
        let mut entry = self.journal.entry();
        Step::Item(f(&mut entry))
    }

    /// `sd_journal_next`, except right after a re-seek to an entry that has been delivered
    /// (`skip`): if the entry it lands on is that one, it is passed over.
    ///
    /// If `test_cursor` or the second `next` fails, the journal is on the delivered entry,
    /// and the next call reads the one after it, so nothing is delivered twice or lost.
    fn advance(&mut self) -> Result<bool> {
        let moved = self.journal.next()?;
        let Some(delivered) = self.skip.take() else {
            return Ok(moved);
        };
        if moved && self.journal.test_cursor(&delivered)? {
            return self.journal.next();
        }
        Ok(moved)
    }

    /// `Follow` only, before it waits: remembers where it is, if an entry has been delivered
    /// since the last time, so that a re-seek after the wake-up can return to it. The cursor
    /// has to be read here: once `sd_journal_process` has run, libsystemd may have forgotten
    /// the current entry (it drops the current file when it is rotated away).
    ///
    /// This is one `sd_journal_get_cursor` per wait that followed at least one entry, and
    /// only on a stream with a filter: the race needs a match, so without one nothing
    /// is remembered and nothing is re-seeked.
    pub(crate) fn remember_position(&mut self) -> Result<()> {
        if self.moved_on && self.journal.has_filter() {
            self.resume = Resume::After(self.journal.current_cursor()?);
            self.moved_on = false;
        }
        Ok(())
    }

    /// `Follow` only: like [`step`](Core::step), for the first step after
    /// `sd_journal_process` has run (an inotify wake-up, or the deadline of
    /// `sd_journal_get_timeout`).
    ///
    /// If that step finds nothing, libsystemd may be holding an entry back (a race with a
    /// match set, documented on `Journal::follow`), so the journal is seeked again to where
    /// the stream is (`resume`) and read once more. The seek makes libsystemd look at the
    /// files afresh. This happens only on a stream with a filter (the race needs a match;
    /// an unfiltered stream returns after the first step), at most once per wake-up, never
    /// in a loop. As always, everything is inside this one call, so nothing is lost if the
    /// stream is dropped.
    pub(crate) fn step_after_wake<T, F>(&mut self, f: &mut F) -> Step<T>
    where
        F: FnMut(&mut EntryRef<'_>) -> Result<T>,
    {
        match self.step(f) {
            Step::CaughtUp => {}
            other => return other,
        }
        if !self.journal.has_filter() {
            return Step::CaughtUp;
        }
        if let Err(error) = self.journal.reseek(&self.resume) {
            return Step::Item(self.read_error(error));
        }
        self.skip = match &self.resume {
            Resume::After(cursor) => Some(cursor.clone()),
            Resume::Head | Resume::Realtime(_) | Resume::At(_) => None,
        };
        self.step(f)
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

/// How long to wait for the deadline that `sd_journal_get_timeout` reported (PLAN.md 2.4,
/// step 4): `None` if there is no deadline; no time at all if it has already passed.
///
/// `timeout_usec` and `now_usec` are `CLOCK_MONOTONIC` microseconds.
pub(crate) fn wait_for(timeout_usec: Option<u64>, now_usec: u64) -> Option<Duration> {
    timeout_usec.map(|deadline| Duration::from_micros(deadline.saturating_sub(now_usec)))
}

/// The timer of the `sd_journal_get_timeout` path: a boxed `Sleep`, made the first time a
/// finite deadline is reported, so that `Follow` is `Unpin` (PLAN.md A7).
#[derive(Default)]
struct Timer {
    /// The deadline (`CLOCK_MONOTONIC` microseconds) the sleep was made for, and the sleep.
    /// The deadline is absolute, so a poll that finds the same deadline again must not
    /// start the wait over.
    sleep: Option<(u64, Pin<Box<Sleep>>)>,
}

impl Timer {
    /// Waits for `deadline_usec`, given the time `now_usec` (both `CLOCK_MONOTONIC`
    /// microseconds). `None` means there is nothing to wait for, so no timer is kept.
    /// Returns `Ready` once the time has passed; until then the task is woken when it does.
    ///
    /// Without a Tokio runtime this is an `InvalidArgument` error instead of a panic (a
    /// runtime without the time driver cannot be detected; `follow()` documents that). A
    /// time too far away to be an `Instant` is treated as no deadline.
    fn poll(
        &mut self,
        cx: &mut Context<'_>,
        deadline_usec: Option<u64>,
        now_usec: u64,
    ) -> Result<Poll<()>> {
        let (Some(deadline), Some(wait)) = (deadline_usec, wait_for(deadline_usec, now_usec))
        else {
            self.sleep = None;
            return Ok(Poll::Pending);
        };
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(Error::invalid_argument(
                "runtime",
                "follow() needs a Tokio runtime with the time driver enabled",
            ));
        }
        if let Some((made_for, sleep)) = &mut self.sleep {
            if *made_for == deadline {
                return Ok(sleep.as_mut().poll(cx));
            }
        }
        let Some(target) = Instant::now().checked_add(wait) else {
            self.sleep = None;
            return Ok(Poll::Pending);
        };
        let (_, sleep) = match &mut self.sleep {
            Some(made) => {
                made.0 = deadline;
                made.1.as_mut().reset(target);
                made
            }
            empty => empty.insert((deadline, Box::pin(tokio::time::sleep_until(target)))),
        };
        Ok(sleep.as_mut().poll(cx))
    }

    /// Nothing is waited for any more.
    fn cancel(&mut self) {
        self.sleep = None;
    }
}

/// What waiting for a change achieved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waited {
    /// The journal's fd was readable and `sd_journal_process` has run: look for entries.
    Changed,
    /// The deadline of `sd_journal_get_timeout` passed and `sd_journal_process` has run.
    TimerFired,
    /// Nothing yet; the task is woken when something happens.
    Pending,
}

/// A stream of the entries of a journal that never ends on its own: at the end of the data
/// it waits for more. Made by [`Journal::follow`], which documents the runtime it needs.
///
/// It implements `futures::Stream<Item = Result<T>>`, where `T` is what the closure returns.
/// It is `Unpin` whatever the closure is, so `StreamExt::next()` works on it directly, and
/// it implements `FusedStream`, whose `is_terminated` is `false` until the error rule has
/// ended the stream (a read error that repeats at the same position, DESIGN.md D12).
///
/// `next()` is cancel-safe, also while the stream waits: dropping it, for example through
/// `tokio::time::timeout`, never loses an entry.
pub struct Follow<F> {
    core: Core,
    f: F,
    /// Made the first time the stream has to wait (PLAN.md 2.4, step 4).
    watch: Option<JournalWatch>,
    timer: Timer,
}

// Nothing in `Follow` is pin-projected: the closure is only called through `&mut`, the
// timer's `Sleep` is boxed, and no field is borrowed from another.
impl<F> Unpin for Follow<F> {}

impl<F> fmt::Debug for Follow<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Follow")
            .field("core", &self.core)
            .field("watching", &self.watch.is_some())
            .finish_non_exhaustive()
    }
}

impl<F> Follow<F> {
    pub(crate) fn new(journal: Journal, f: F) -> Self {
        Follow {
            core: Core::new(journal),
            f,
            watch: None,
            timer: Timer::default(),
        }
    }

    /// Step 4 of PLAN.md 2.4, after `sd_journal_next` found no entry: wait for the journal's
    /// fd or the deadline of `sd_journal_get_timeout`, and call `sd_journal_process`.
    fn wait(&mut self, cx: &mut Context<'_>) -> Result<Waited> {
        let watch = match &mut self.watch {
            Some(watch) => watch,
            empty => empty.insert(JournalWatch::new(self.core.journal.raw_mut())?),
        };
        let raw = self.core.journal.raw_mut();
        if let Poll::Ready(processed) = watch.poll_wait(raw, cx) {
            processed?;
            self.timer.cancel();
            return Ok(Waited::Changed);
        }
        // The fd is not ready. libsystemd may still want `process` at a deadline.
        //
        // Known test gap (accepted by the owner): no
        // integration test reaches the finite-deadline branch below, because libsystemd
        // reports a finite `sd_journal_get_timeout` only for journal files on a network file
        // system (DESIGN.md 6.11, V18) and the test containers have none. The unit tests of
        // `wait_for` and of the timer cover the conversion and the `Sleep` handling.
        let timeout = raw.timeout_usec()?;
        let now = match timeout {
            Some(_) => sys::monotonic_now_usec()?,
            None => 0,
        };
        match self.timer.poll(cx, timeout, now)? {
            Poll::Ready(()) => {
                raw.process()?;
                Ok(Waited::TimerFired)
            }
            Poll::Pending => Ok(Waited::Pending),
        }
    }
}

impl<T, F> Stream for Follow<F>
where
    F: FnMut(&mut EntryRef<'_>) -> Result<T>,
{
    type Item = Result<T>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.core.is_ended() {
            return Poll::Ready(None);
        }
        // As for `Entries`: nothing has been read if the budget is used up. A return of
        // `Pending` below drops `coop` without `made_progress`, which gives the budget back.
        let coop = ready!(tokio::task::coop::poll_proceed(cx));
        let mut timer_fired = false;
        // Whether `sd_journal_process` has run since the last step.
        let mut woken = false;
        loop {
            let step = if std::mem::take(&mut woken) {
                this.core.step_after_wake(&mut this.f)
            } else {
                this.core.step(&mut this.f)
            };
            match step {
                Step::Item(item) => {
                    coop.made_progress();
                    return Poll::Ready(Some(item));
                }
                Step::Ended => return Poll::Ready(None),
                Step::CaughtUp => {}
            }
            if let Err(error) = this.core.remember_position() {
                coop.made_progress();
                return Poll::Ready(Some(this.core.read_error(error)));
            }
            match this.wait(cx) {
                Ok(Waited::Changed) => woken = true,
                Ok(Waited::TimerFired) => {
                    woken = true;
                    // A deadline that is already past again after `process` would make this
                    // loop spin; go through the scheduler instead.
                    if timer_fired {
                        cx.waker().wake_by_ref();
                        return Poll::Pending;
                    }
                    timer_fired = true;
                }
                Ok(Waited::Pending) => return Poll::Pending,
                Err(error) => {
                    coop.made_progress();
                    return Poll::Ready(Some(this.core.read_error(error)));
                }
            }
        }
    }
}

impl<T, F> FusedStream for Follow<F>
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

    #[test]
    fn follow_is_send_when_the_closure_is_and_always_unpin() {
        assert_send::<Follow<fn(&mut EntryRef<'_>) -> Result<u8>>>();
        assert_unpin::<Follow<fn(&mut EntryRef<'_>) -> Result<u8>>>();
        // Unpin whatever the closure is, even one that is not.
        assert_unpin::<Follow<PhantomPinned>>();
        static_assertions::assert_not_impl_any!(Follow<std::rc::Rc<u8>>: Send);
        static_assertions::assert_not_impl_any!(Follow<fn(&mut EntryRef<'_>) -> Result<u8>>: Sync);
    }

    #[test]
    fn follow_is_a_fused_stream_with_the_item_type_of_the_closure() {
        fn is_stream<S: Stream<Item = Result<u8>> + FusedStream + Unpin>() {}
        is_stream::<Follow<fn(&mut EntryRef<'_>) -> Result<u8>>>();
    }

    #[test]
    fn a_new_follow_is_not_terminated_and_has_no_watch_yet() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open_directory(dir.path()).unwrap();
        let stream = journal.follow(|_| Ok(()));
        assert!(!stream.is_terminated());
        // The watch is made the first time the stream has to wait, not before.
        assert!(stream.watch.is_none());
    }

    // The re-seek after a wake-up (DESIGN.md 4.3b) is only for streams with a filter. The
    // probes below use an empty folder and a position that cannot be sought to or read, so
    // that whether libsystemd was asked shows as an error; a filtered core is the control.

    /// A core over an empty folder that has already taken its first step (the start seek is
    /// finished), with the filter `_SYSTEMD_UNIT=a` if `filtered`.
    fn started_core(dir: &tempfile::TempDir, filtered: bool) -> Core {
        let mut journal = Journal::open_directory(dir.path()).unwrap();
        if filtered {
            journal
                .add_filter(crate::filter::Filter::new().unit("a"))
                .unwrap();
        }
        let mut core = Core::new(journal);
        assert!(matches!(core.step(&mut |_| Ok(())), Step::CaughtUp));
        core
    }

    #[test]
    fn a_stream_with_a_filter_re_seeks_after_a_wake_up_that_found_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = started_core(&dir, true);
        // A cursor libsystemd rejects: the seek fails if, and only if, it is made.
        core.resume = Resume::At(CString::new("garbage").unwrap());
        assert!(matches!(
            core.step_after_wake(&mut |_| Ok(())),
            Step::Item(Err(_))
        ));
    }

    #[test]
    fn a_stream_without_a_filter_does_not_re_seek_after_a_wake_up() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = started_core(&dir, false);
        core.resume = Resume::At(CString::new("garbage").unwrap());
        // No seek is made, so there is no error, and the position is not used.
        assert!(matches!(
            core.step_after_wake(&mut |_| Ok(())),
            Step::CaughtUp
        ));
        assert!(core.skip.is_none());
    }

    #[test]
    fn a_stream_with_a_filter_reads_the_cursor_before_it_waits() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = started_core(&dir, true);
        // An entry was delivered, so the cursor is read; there is no current entry here,
        // so libsystemd fails.
        core.moved_on = true;
        assert!(core.remember_position().is_err());
    }

    #[test]
    fn a_stream_without_a_filter_does_not_read_the_cursor_before_it_waits() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = started_core(&dir, false);
        core.moved_on = true;
        assert_eq!(core.remember_position(), Ok(()));
        assert_eq!(core.resume, Resume::Head);
    }

    // The conversion of the deadline from `sd_journal_get_timeout` (PLAN.md section 4).
    const SECOND: u64 = 1_000_000;

    #[test]
    fn the_unsigned_maximum_means_no_deadline() {
        assert_eq!(sys::timeout_from_raw(u64::MAX), None);
        assert_eq!(wait_for(sys::timeout_from_raw(u64::MAX), 5 * SECOND), None);
        assert_eq!(sys::timeout_from_raw(0), Some(0));
        assert_eq!(sys::timeout_from_raw(u64::MAX - 1), Some(u64::MAX - 1));
    }

    #[test]
    fn a_deadline_in_the_past_is_now() {
        let now = 100 * SECOND;
        assert_eq!(wait_for(Some(now - 1), now), Some(Duration::ZERO));
        assert_eq!(wait_for(Some(0), now), Some(Duration::ZERO));
        assert_eq!(wait_for(Some(now), now), Some(Duration::ZERO));
    }

    #[test]
    fn a_deadline_in_the_future_is_the_time_until_it() {
        let now = 100 * SECOND;
        assert_eq!(wait_for(Some(now + 1), now), Some(Duration::from_micros(1)));
        assert_eq!(
            wait_for(Some(now + 2 * SECOND), now),
            Some(Duration::from_secs(2))
        );
    }

    #[test]
    fn a_deadline_far_in_the_future_does_not_overflow() {
        assert_eq!(
            wait_for(Some(u64::MAX - 1), 0),
            Some(Duration::from_micros(u64::MAX - 1))
        );
        assert_eq!(
            wait_for(Some(u64::MAX - 1), u64::MAX - 1),
            Some(Duration::ZERO)
        );
        // Also when `now` is past it by a lot.
        assert_eq!(wait_for(Some(1), u64::MAX), Some(Duration::ZERO));
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn now_usec() -> u64 {
        sys::monotonic_now_usec().unwrap()
    }

    /// Polls `timer` as a future that is ready when the time has passed, reading the clock
    /// at every poll, as `Follow` does. `deadline` is an absolute `CLOCK_MONOTONIC` time.
    async fn timer_passes(timer: &mut Timer, deadline: Option<u64>) -> Result<()> {
        std::future::poll_fn(|cx| match timer.poll(cx, deadline, now_usec()) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(())) => Poll::Ready(Ok(())),
            Err(error) => Poll::Ready(Err(error)),
        })
        .await
    }

    /// Whether the timer stays pending for 30 ms.
    async fn timer_stays_pending(timer: &mut Timer, deadline: Option<u64>) -> bool {
        tokio::time::timeout(Duration::from_millis(30), timer_passes(timer, deadline))
            .await
            .is_err()
    }

    async fn timer_fires_within_ten_seconds(timer: &mut Timer, deadline: Option<u64>) {
        let fired = tokio::time::timeout(Duration::from_secs(10), timer_passes(timer, deadline));
        assert_eq!(fired.await, Ok(Ok(())));
    }

    #[test]
    fn the_timer_fires_for_a_deadline_in_the_past() {
        runtime().block_on(async {
            let mut timer = Timer::default();
            timer_fires_within_ten_seconds(&mut timer, Some(now_usec())).await;
            let mut timer = Timer::default();
            timer_fires_within_ten_seconds(&mut timer, Some(1)).await;
        });
    }

    #[test]
    fn the_timer_waits_for_a_deadline_in_the_future() {
        runtime().block_on(async {
            let mut timer = Timer::default();
            let start = std::time::Instant::now();
            let deadline = now_usec() + 60_000;
            timer_fires_within_ten_seconds(&mut timer, Some(deadline)).await;
            // Timers never fire early.
            assert!(start.elapsed() >= Duration::from_millis(59));
            assert!(now_usec() >= deadline);
        });
    }

    #[test]
    fn the_timer_is_reset_by_a_new_deadline() {
        runtime().block_on(async {
            let mut timer = Timer::default();
            // A first deadline an hour away: pending. The next poll gives a deadline that
            // has passed, and the same timer fires.
            assert!(timer_stays_pending(&mut timer, Some(now_usec() + 3_600 * SECOND)).await);
            assert!(timer.sleep.is_some());
            timer_fires_within_ten_seconds(&mut timer, Some(now_usec())).await;
        });
    }

    #[test]
    fn the_timer_keeps_its_sleep_while_the_deadline_stays_the_same() {
        runtime().block_on(async {
            let mut timer = Timer::default();
            let deadline = now_usec() + 3_600 * SECOND;
            let address = |timer: &Timer| {
                timer
                    .sleep
                    .as_ref()
                    .map(|(deadline, sleep)| (*deadline, sleep.as_ref().get_ref() as *const Sleep))
            };
            assert!(timer_stays_pending(&mut timer, Some(deadline)).await);
            let first = address(&timer);
            assert!(first.is_some());
            assert!(timer_stays_pending(&mut timer, Some(deadline)).await);
            assert_eq!(address(&timer), first, "the wait was started over");
            // A different deadline changes the deadline that is kept, on the same sleep.
            assert!(timer_stays_pending(&mut timer, Some(deadline + SECOND)).await);
            let (kept, sleep) = address(&timer).unwrap();
            assert_eq!(kept, deadline + SECOND);
            assert_eq!(Some(sleep), first.map(|(_, sleep)| sleep));
        });
    }

    #[test]
    fn no_deadline_means_no_timer_and_a_pending_poll() {
        runtime().block_on(async {
            let mut timer = Timer::default();
            assert!(timer_stays_pending(&mut timer, Some(now_usec() + 3_600 * SECOND)).await);
            assert!(timer.sleep.is_some());
            // The deadline went away (libsystemd reports none): the timer is dropped.
            assert!(timer_stays_pending(&mut timer, None).await);
            assert!(timer.sleep.is_none());
        });
    }

    #[test]
    fn a_deadline_very_far_away_is_a_timer_that_does_not_panic() {
        runtime().block_on(async {
            let mut timer = Timer::default();
            assert!(timer_stays_pending(&mut timer, Some(u64::MAX - 1)).await);
            assert!(timer.sleep.is_some());
        });
    }

    #[test]
    fn the_timer_without_a_tokio_runtime_is_an_error_not_a_panic() {
        let waker = futures::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        let mut timer = Timer::default();
        let error = timer
            .poll(&mut cx, Some(now_usec() + SECOND), now_usec())
            .unwrap_err();
        assert!(
            matches!(
                error,
                Error::InvalidArgument {
                    what: "runtime",
                    ..
                }
            ),
            "{error}"
        );
        // With nothing to wait for it needs no runtime.
        assert_eq!(timer.poll(&mut cx, None, now_usec()), Ok(Poll::Pending));
    }
}
