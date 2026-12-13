// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Context of an actor that runs as a Tokio task: its futures, timers and streams.
//!
//! Each future ends in a callback that gets the actor and the context. A stream runs its
//! callback for each item. The actor loop runs the callbacks between messages, one at a
//! time, so a callback never runs while a message is handled.
//!
//! The scheduling follows actix 0.13 (`ContextFut`, `Mailbox`, `fut::stream::Finish`). A row
//! marked "decided" or "differs" is not the same as in actix. "Entry" is a future, timer or
//! stream of the context. Tests are in this file and in `tests.rs`.
//!
//! | Rule | actix 0.13 | Here | Test |
//! |---|---|---|---|
//! | Messages in a row | Up to 256 in one mailbox poll, then the task wakes itself | Same | `loop_polls_the_futures_after_a_burst_of_messages` |
//! | Coop budget of the mailbox | Own channel: uses no budget | The receive runs unconstrained: uses no budget | `loop_polls_the_futures_after_a_burst_of_messages` |
//! | Coop budget of the entries | All entries share the budget of one task poll | Same | `stream_with_more_items_than_the_budget_runs_all` |
//! | Messages and entries | The mailbox batch first, then one pass over the entries | Same | `loop_runs_a_queued_message_before_a_ready_callback` |
//! | Message that comes during a pass | Waits for the end of the pass. After a cancel, the next `Pending` entry ends the pass (`context_impl.rs:415-421`, `continue 'outer`): mailbox, then a new pass from the first entry | Waits for the end of the pass. After a cancel, the pass goes on (differs) | `loop_polls_all_entries_before_a_new_message`, `cancel_of_an_earlier_entry_in_a_callback_keeps_the_pass`, `model::each_ready_entry_runs_in_the_first_pass_that_can_run_it` |
//! | Entry started in a handler or callback | Started in a callback: polled in the next pass, after the mailbox. Started in a handler: the next pass merges it at its end, and the pass after that polls it | Same | `entry_started_in_a_callback_runs_in_the_next_pass`, `loop_polls_a_new_entry_after_the_mailbox`, `model::each_ready_entry_runs_in_the_first_pass_that_can_run_it` |
//! | New pass in the same task poll | Only after a start or cancel; otherwise wait for a waker | Same | `loop_yields_after_a_pass_without_start_or_cancel` |
//! | After 256 messages | Pass, then the mailbox again after a start or cancel | Pass, then the task always yields (differs: other tasks run after each 256 messages) | `loop_polls_the_futures_after_a_burst_of_messages`, `loop_yields_after_a_burst_of_messages` |
//! | Order in a pass | List order; an ended entry is swap-removed, so the last one moves to its place | Start order (differs) | `pass_runs_ready_entries_in_start_order`, `cancel_of_an_earlier_entry_in_a_callback_keeps_the_pass` |
//! | Stream items in one poll | All ready items, until `Pending` (`finish()`) | Same | `stream_runs_all_ready_items_in_one_pass`, `model::each_ready_entry_runs_in_the_first_pass_that_can_run_it` |
//! | Stream items after stop or cancel | The drain goes on | The drain ends (decided) | `stop_in_a_stream_callback_ends_the_drain`, `stream_items_run_in_order_and_cancel_in_a_callback_ends_it`, `model::each_ready_entry_runs_in_the_first_pass_that_can_run_it` |
//! | Stop | No message and no entry after stop | Same | `loop_runs_nothing_after_stop`, `stop_in_a_callback_ends_the_pass`, `model::each_ready_entry_runs_in_the_first_pass_that_can_run_it` |
//! | Cancel | Late: the entry is dropped when the pass, or a later one, next meets a `Pending` entry; a ready one can still run before that. That `Pending` entry ends the pass (`context_impl.rs:415-421`, `continue 'outer`): mailbox, then a new pass from the first entry | At once: the callback never runs after `cancel`, and the pass goes on (differs) | `cancel_stops_a_future_that_is_ready`, `cancel_of_an_ended_entry_does_nothing`, `cancel_in_a_callback_stops_an_entry_that_is_ready_in_the_same_pass`, `model::each_ready_entry_runs_in_the_first_pass_that_can_run_it` |
//! | Waking | One task waker for all entries | Same | `wake_of_an_earlier_entry_in_a_callback_runs_it` |
//! | End | No address and no entry: the actor stops | Same | `loop_ends_when_the_addresses_are_dropped_and_it_is_idle` |
//! | `run_later` | Tokio `sleep` | Same | `run_later_runs_in_time_order` |
//! | `run_interval` | The next tick follows the last deadline | [`MissedTickBehavior::Delay`] (decided) | `interval_ticks_after_each_period_until_canceled`, `interval_after_a_late_tick_waits_a_full_period` |
//! | Time in the actor | Not set by actix (its timers use tokio `Instant`, `utils.rs:12`) | Tokio `Instant` in all actor-owned state | - |
//! | Chained step (`then`) | The next future of a `.then()` chain runs in the same item poll | Each step is a new entry, polled in the next pass, after up to 256 messages (differs). A new command's `stop_runs` can land between "got lock" and "first send" (`run.rs` `start_run`), so the long run sends nothing. The lock is held and the epoch is checked at the first poll, so this is safe. `run.rs` `send_again` (delay, wait, then the run) and `siri.rs` (`connect_ended`, then the session) have the same steps | `entry_started_in_a_callback_runs_in_the_next_pass`. The safety: checked by reading (`run.rs` `until_stopped` is `biased` and `wait_for` checks the current value), and `until_stopped_ends_a_long_run_at_a_stop` (stop before the first poll) |
//! | Device events | In the mailbox of the receiving actor, in order with its other messages | On their own channel to the `DeviceLink` of the device; configurations on a channel to the device manager (decided) | `driver::link` tests |
//! | Task dropped (runtime shutdown) | `stopped` runs from `Drop` (`context_impl.rs:222-234`) | `stopped` does not run (differs). No effect: `close` drops the handle, and the cache delete needs `Stop`, which runs `stopped` | - |

use futures::Stream;
use pin_project_lite::pin_project;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::time::{Instant, MissedTickBehavior};

/// Stops a future, timer or stream of a [`Ctx`], see [`Ctx::cancel`].
#[derive(Debug)]
pub(crate) struct SpawnHandle(u64);

/// Handles one message type, with the actor and its context.
pub(crate) trait Handler<M>: Sized {
    type Result;

    fn handle(&mut self, msg: M, ctx: &mut Ctx<Self>) -> Self::Result;
}

/// A future or stream of a [`Ctx`], with its callback.
trait Entry<A> {
    /// Poll the future or stream, and run the callback for each output. `Ready` when the
    /// future or stream has ended.
    fn poll_run(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        act: &mut A,
        ctx: &mut Ctx<A>,
    ) -> Poll<()>;
}

pin_project! {
    /// A future and the callback for its output.
    struct Spawned<F, C> {
        #[pin]
        fut: F,
        then: Option<C>,
    }
}

impl<A, F, C> Entry<A> for Spawned<F, C>
where
    F: Future,
    C: FnOnce(F::Output, &mut A, &mut Ctx<A>),
{
    fn poll_run(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        act: &mut A,
        ctx: &mut Ctx<A>,
    ) -> Poll<()> {
        let this = self.project();
        let out = ready!(this.fut.poll(cx));
        if let Some(then) = this.then.take() {
            then(out, act, ctx);
        }
        Poll::Ready(())
    }
}

pin_project! {
    /// A stream and the callback for each of its items.
    struct Streamed<S, C> {
        #[pin]
        stream: S,
        f: C,
    }
}

impl<A, S, C> Entry<A> for Streamed<S, C>
where
    S: Stream,
    C: FnMut(S::Item, &mut A, &mut Ctx<A>),
{
    fn poll_run(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        act: &mut A,
        ctx: &mut Ctx<A>,
    ) -> Poll<()> {
        let mut this = self.project();
        // All ready items, as actix `finish()` does.
        while let Some(item) = ready!(this.stream.as_mut().poll_next(cx)) {
            (this.f)(item, act, ctx);
            if ctx.stopping || ctx.run == Run::Canceled {
                return Poll::Pending;
            }
        }
        Poll::Ready(())
    }
}

/// An entry of a [`Ctx`]. `entry` is `None` while it is polled.
struct Slot<A> {
    id: u64,
    entry: Option<Pin<Box<dyn Entry<A>>>>,
}

/// State of the entry that [`Ctx::poll_pass`] polls.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Run {
    /// No entry is polled.
    Idle,
    /// The entry at [`Ctx::running`] is polled.
    Polled,
    /// The polled entry was canceled. [`Ctx::running`] is the index of the entry after it.
    Canceled,
}

/// The futures of an actor, and whether it stops.
pub(crate) struct Ctx<A> {
    /// In the order they were started.
    entries: Vec<Slot<A>>,
    /// A pass polls `entries[..merged]`. The entries after them were started after the last
    /// pass began. A pass merges them at its end, so the pass after it polls them.
    merged: usize,
    next_id: u64,
    /// An entry was started or canceled since the last pass ended.
    changed: bool,
    /// Index of the polled entry, see [`Run`].
    running: usize,
    run: Run,
    stopping: bool,
}

impl<A: 'static> Ctx<A> {
    pub(super) const fn new() -> Self {
        Self {
            entries: Vec::new(),
            merged: 0,
            next_id: 0,
            changed: false,
            running: 0,
            run: Run::Idle,
            stopping: false,
        }
    }

    /// Keep `entry`. One allocation: the box.
    fn push(&mut self, entry: impl Entry<A> + 'static) -> SpawnHandle {
        let id = self.next_id;
        self.next_id += 1;
        self.entries.push(Slot {
            id,
            entry: Some(Box::pin(entry)),
        });
        self.changed = true;
        SpawnHandle(id)
    }

    /// Run `fut`, then `then` with its output on the actor.
    pub(crate) fn spawn<F, C>(&mut self, fut: F, then: C) -> SpawnHandle
    where
        F: Future + 'static,
        C: FnOnce(F::Output, &mut A, &mut Self) + 'static,
    {
        self.push(Spawned {
            fut,
            then: Some(then),
        })
    }

    /// Run `f` on the actor after `delay`.
    pub(crate) fn run_later<C>(&mut self, delay: Duration, f: C) -> SpawnHandle
    where
        C: FnOnce(&mut A, &mut Self) + 'static,
    {
        self.spawn(tokio::time::sleep(delay), move |(), act, ctx| f(act, ctx))
    }

    /// Run `f` on the actor every `period`, first after one `period`. A late tick moves the
    /// next ones ([`MissedTickBehavior::Delay`]). `period` must not be zero.
    ///
    /// Two allocations: the entry box, and the `Sleep` that the tokio `Interval` boxes. The
    /// actor calls it once per connect.
    pub(crate) fn run_interval<C>(&mut self, period: Duration, mut f: C) -> SpawnHandle
    where
        C: FnMut(&mut A, &mut Self) + 'static,
    {
        let mut interval = tokio::time::interval_at(Instant::now() + period, period);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let ticks = futures::stream::poll_fn(move |cx| interval.poll_tick(cx).map(Some));
        self.spawn_stream(ticks, move |_, act, ctx| f(act, ctx))
    }

    /// Run `f` on the actor for each item of `stream`, one item at a time. A pass runs all
    /// items that are ready.
    pub(crate) fn spawn_stream<S, C>(&mut self, stream: S, f: C) -> SpawnHandle
    where
        S: Stream + 'static,
        C: FnMut(S::Item, &mut A, &mut Self) + 'static,
    {
        self.push(Streamed { stream, f })
    }

    /// Stop a future, timer or stream, and drop it. Its callback does not run after this call,
    /// also when its future is ready. Does nothing when it has already ended.
    pub(crate) fn cancel(&mut self, handle: SpawnHandle) {
        self.changed = true;
        let Some(i) = self.entries.iter().position(|s| s.id == handle.0) else {
            return;
        };
        // The polled entry is dropped when its callback returns.
        self.remove(i);
        if self.run != Run::Idle {
            match i.cmp(&self.running) {
                std::cmp::Ordering::Less => self.running -= 1,
                std::cmp::Ordering::Equal => self.run = Run::Canceled,
                std::cmp::Ordering::Greater => {}
            }
        }
    }

    /// Stop the actor after the message or callback that runs now. No message or callback runs
    /// after it.
    pub(crate) const fn stop(&mut self) {
        self.stopping = true;
    }

    pub(super) const fn stopping(&self) -> bool {
        self.stopping
    }

    pub(super) const fn is_idle(&self) -> bool {
        self.entries.is_empty()
    }

    fn remove(&mut self, i: usize) {
        self.entries.remove(i);
        if i < self.merged {
            self.merged -= 1;
        }
    }

    /// Poll each entry once, in the order they were started, and run the callbacks of the
    /// entries that have an output. Entries started after the last pass began are not polled:
    /// this pass merges them at its end, so the next pass polls them. Ends when the actor
    /// stops.
    ///
    /// Returns `true` when an entry was started or canceled since the last pass ended: the
    /// loop then reads the messages and runs the next pass, as actix does. With `false`, all
    /// entries wait for their wakers.
    pub(super) fn poll_pass(&mut self, act: &mut A, cx: &mut Context<'_>) -> bool {
        debug_assert!(self.run == Run::Idle, "a pass runs in a callback of a pass");
        let mut i = 0;
        while i < self.merged && !self.stopping {
            let Some(mut entry) = self.entries[i].entry.take() else {
                // Only the polled entry has no future, and passes do not nest.
                i += 1;
                continue;
            };
            self.running = i;
            self.run = Run::Polled;
            let poll = entry.as_mut().poll_run(cx, act, self);
            let canceled = self.run == Run::Canceled;
            self.run = Run::Idle;
            // A callback can cancel entries before this one, which moves it to a lower index.
            i = self.running;
            if canceled {
                // `entries[i]` is the entry after the canceled one.
                drop(entry);
            } else if poll.is_ready() {
                self.remove(i);
            } else {
                self.entries[i].entry = Some(entry);
                i += 1;
            }
        }
        self.merged = self.entries.len();
        std::mem::take(&mut self.changed)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::test_support::WAIT_LIMIT;
    use std::cell::RefCell;
    use std::rc::Rc;
    use tokio::sync::{mpsc, oneshot};

    /// Test actor: the callbacks that ran, in order.
    #[derive(Default)]
    struct Log(Vec<&'static str>);

    /// Run passes of `ctx` until it has no entries, or until `done` returns `true`, within
    /// [`WAIT_LIMIT`]. The limit is checked before each poll, so a lost wake fails the test.
    async fn run_passes(act: &mut Log, ctx: &mut Ctx<Log>, done: impl Fn(&Log) -> bool) {
        let run = std::future::poll_fn(|cx| {
            loop {
                if ctx.is_idle() || done(act) {
                    return Poll::Ready(());
                }
                if !ctx.poll_pass(act, cx) {
                    return if ctx.is_idle() || done(act) {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    };
                }
            }
        });
        tokio::select! {
            biased;
            _ = tokio::time::timeout(WAIT_LIMIT, std::future::pending::<()>()) => {
                panic!("callbacks in time")
            }
            () = run => {}
        }
    }

    /// Run passes until `ctx` has no entries.
    async fn until_idle(act: &mut Log, ctx: &mut Ctx<Log>) {
        run_passes(act, ctx, |_| false).await;
    }

    /// Run passes until `n` callbacks ran.
    async fn until_ran(act: &mut Log, ctx: &mut Ctx<Log>, n: usize) {
        run_passes(act, ctx, move |log| log.0.len() >= n).await;
    }

    /// A tokio future that is ready and uses coop budget.
    pub(in super::super) fn ready_rx() -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        tx.send(()).expect("send");
        rx
    }

    /// The handle in `slot`, set after the spawn.
    type HandleSlot = Rc<RefCell<Option<SpawnHandle>>>;

    #[tokio::test(start_paused = true)]
    async fn cancel_stops_a_future_that_is_ready() {
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        let handle = ctx.spawn(ready_rx(), |_, act: &mut Log, _| act.0.push("ready"));
        ctx.run_later(Duration::from_secs(1), |act, _| act.0.push("later"));
        ctx.cancel(handle);
        until_idle(&mut act, &mut ctx).await;
        assert_eq!(vec!["later"], act.0);
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_of_an_ended_entry_does_nothing() {
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        let handle = ctx.spawn(ready_rx(), |_, act: &mut Log, _| act.0.push("ready"));
        until_ran(&mut act, &mut ctx, 1).await;
        ctx.run_later(Duration::from_secs(1), |act, _| act.0.push("later"));
        ctx.cancel(handle);
        assert!(!ctx.is_idle());
        until_idle(&mut act, &mut ctx).await;
        assert_eq!(vec!["ready", "later"], act.0);
    }

    #[tokio::test]
    async fn cancel_in_a_callback_stops_an_entry_that_is_ready_in_the_same_pass() {
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        let second = HandleSlot::default();
        let own = Rc::clone(&second);
        ctx.spawn(ready_rx(), move |_, act: &mut Log, ctx| {
            act.0.push("first");
            if let Some(h) = own.borrow_mut().take() {
                ctx.cancel(h);
            }
        });
        let h = ctx.spawn(ready_rx(), |_, act: &mut Log, _| act.0.push("second"));
        *second.borrow_mut() = Some(h);
        until_idle(&mut act, &mut ctx).await;
        assert_eq!(vec!["first"], act.0);
    }

    /// The callback of a stream cancels an entry before it: the stream moves to a lower index,
    /// and the entry after it still runs in the same pass, once.
    #[tokio::test]
    async fn cancel_of_an_earlier_entry_in_a_callback_keeps_the_pass() {
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        let (_wait, wait_rx) = oneshot::channel::<()>();
        let earlier = ctx.spawn(wait_rx, |_, act: &mut Log, _| act.0.push("earlier"));
        let slot = HandleSlot::new(RefCell::new(Some(earlier)));
        let (items, rx) = mpsc::unbounded_channel();
        ctx.spawn_stream(
            tokio_stream::wrappers::UnboundedReceiverStream::new(rx),
            move |item, act: &mut Log, ctx| {
                act.0.push(item);
                if let Some(h) = slot.borrow_mut().take() {
                    ctx.cancel(h);
                }
            },
        );
        ctx.spawn(ready_rx(), |_, act: &mut Log, _| act.0.push("later"));
        let mut cx = Context::from_waker(std::task::Waker::noop());
        // The first pass only merges the entries.
        assert!(ctx.poll_pass(&mut act, &mut cx));
        items.send("item").expect("send");
        assert!(ctx.poll_pass(&mut act, &mut cx), "canceled");
        assert_eq!(vec!["item", "later"], act.0);
        items.send("next").expect("send");
        assert!(!ctx.poll_pass(&mut act, &mut cx));
        assert_eq!(vec!["item", "later", "next"], act.0);
        assert_eq!(1, ctx.entries.len(), "the stream is left");
    }

    /// A callback makes an entry ready that this pass has already polled. The waker of the
    /// task runs the next pass.
    #[tokio::test]
    async fn wake_of_an_earlier_entry_in_a_callback_runs_it() {
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        let (tx, rx) = oneshot::channel();
        ctx.spawn(rx, |_, act: &mut Log, _| act.0.push("woken"));
        ctx.spawn(ready_rx(), move |_, act: &mut Log, _| {
            act.0.push("waker");
            let _ = tx.send(());
        });
        until_idle(&mut act, &mut ctx).await;
        assert_eq!(vec!["waker", "woken"], act.0);
    }

    #[tokio::test]
    async fn entry_started_in_a_callback_runs_in_the_next_pass() {
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        ctx.spawn(ready_rx(), |_, act: &mut Log, ctx| {
            act.0.push("outer");
            ctx.spawn(ready_rx(), |_, act: &mut Log, _| act.0.push("inner"));
        });
        ctx.spawn(ready_rx(), |_, act: &mut Log, _| act.0.push("second"));
        let mut cx = Context::from_waker(std::task::Waker::noop());
        assert!(ctx.poll_pass(&mut act, &mut cx), "merged");
        assert!(ctx.poll_pass(&mut act, &mut cx), "started");
        assert_eq!(vec!["outer", "second"], act.0);
        assert!(!ctx.poll_pass(&mut act, &mut cx));
        assert_eq!(vec!["outer", "second", "inner"], act.0);
        assert!(ctx.is_idle());
    }

    /// With actix, the third entry would run second: it takes the place of the first one.
    #[tokio::test]
    async fn pass_runs_ready_entries_in_start_order() {
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        for name in ["a", "b", "c"] {
            ctx.spawn(ready_rx(), move |_, act: &mut Log, _| act.0.push(name));
        }
        until_idle(&mut act, &mut ctx).await;
        assert_eq!(vec!["a", "b", "c"], act.0);
    }

    #[tokio::test]
    async fn stop_in_a_callback_ends_the_pass() {
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        ctx.spawn(ready_rx(), |_, act: &mut Log, ctx| {
            act.0.push("stop");
            ctx.stop();
        });
        ctx.spawn(ready_rx(), |_, act: &mut Log, _| act.0.push("second"));
        let mut cx = Context::from_waker(std::task::Waker::noop());
        while ctx.poll_pass(&mut act, &mut cx) {}
        assert_eq!(vec!["stop"], act.0);
        assert!(ctx.stopping());
    }

    #[tokio::test(start_paused = true)]
    async fn run_later_runs_in_time_order() {
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        ctx.run_later(Duration::from_secs(2), |act, _| act.0.push("2 s"));
        ctx.run_later(Duration::from_secs(1), |act, _| act.0.push("1 s"));
        let start = Instant::now();
        until_idle(&mut act, &mut ctx).await;
        assert_eq!(vec!["1 s", "2 s"], act.0);
        assert_eq!(2, start.elapsed().as_secs());
    }

    #[tokio::test(start_paused = true)]
    async fn interval_ticks_after_each_period_until_canceled() {
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        let start = Instant::now();
        let ticks = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&ticks);
        let handle = ctx.run_interval(Duration::from_secs(2), move |act, _| {
            act.0.push("tick");
            seen.borrow_mut().push(start.elapsed().as_secs());
        });
        until_ran(&mut act, &mut ctx, 3).await;
        assert_eq!(vec![2, 4, 6], *ticks.borrow());
        ctx.cancel(handle);
        assert!(ctx.is_idle(), "canceled");
        assert_eq!(3, act.0.len());
    }

    /// A late tick moves the next ones: [`MissedTickBehavior::Delay`].
    #[tokio::test(start_paused = true)]
    async fn interval_after_a_late_tick_waits_a_full_period() {
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        let start = Instant::now();
        let ticks = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&ticks);
        ctx.run_interval(Duration::from_secs(2), move |act, _| {
            act.0.push("tick");
            seen.borrow_mut().push(start.elapsed().as_secs());
        });
        let mut cx = Context::from_waker(std::task::Waker::noop());
        assert!(ctx.poll_pass(&mut act, &mut cx), "merged");
        // Part of the time check: the first tick is 5 s late.
        tokio::time::advance(Duration::from_secs(7)).await;
        until_ran(&mut act, &mut ctx, 2).await;
        assert_eq!(vec![7, 9], *ticks.borrow());
    }

    #[tokio::test]
    async fn stream_items_run_in_order_and_cancel_in_a_callback_ends_it() {
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        let handle = HandleSlot::default();
        let own = Rc::clone(&handle);
        let (items, rx) = mpsc::unbounded_channel();
        for item in ["a", "b", "c"] {
            items.send(item).expect("send");
        }
        let h = ctx.spawn_stream(
            tokio_stream::wrappers::UnboundedReceiverStream::new(rx),
            move |item, act: &mut Log, ctx| {
                act.0.push(item);
                if item == "b"
                    && let Some(h) = own.borrow_mut().take()
                {
                    ctx.cancel(h);
                }
            },
        );
        *handle.borrow_mut() = Some(h);
        until_idle(&mut act, &mut ctx).await;
        assert_eq!(vec!["a", "b"], act.0);
    }

    #[tokio::test]
    async fn stream_runs_all_ready_items_in_one_pass() {
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        let (items, rx) = mpsc::unbounded_channel();
        ctx.spawn_stream(
            tokio_stream::wrappers::UnboundedReceiverStream::new(rx),
            |item, act: &mut Log, _| act.0.push(item),
        );
        let mut cx = Context::from_waker(std::task::Waker::noop());
        assert!(ctx.poll_pass(&mut act, &mut cx), "merged");
        for item in ["a", "b", "c"] {
            items.send(item).expect("send");
        }
        assert!(!ctx.poll_pass(&mut act, &mut cx));
        assert_eq!(vec!["a", "b", "c"], act.0);
        drop(items);
        assert!(!ctx.poll_pass(&mut act, &mut cx));
        assert!(ctx.is_idle(), "ended");
    }

    #[tokio::test]
    async fn stop_in_a_stream_callback_ends_the_drain() {
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        let (items, rx) = mpsc::unbounded_channel();
        for item in ["a", "b"] {
            items.send(item).expect("send");
        }
        ctx.spawn_stream(
            tokio_stream::wrappers::UnboundedReceiverStream::new(rx),
            |item, act: &mut Log, ctx| {
                act.0.push(item);
                ctx.stop();
            },
        );
        let mut cx = Context::from_waker(std::task::Waker::noop());
        while ctx.poll_pass(&mut act, &mut cx) {}
        assert_eq!(vec!["a"], act.0);
    }

    /// The stream uses up the coop budget of the task poll. The rest of the items runs in the
    /// next task polls.
    #[tokio::test]
    async fn stream_with_more_items_than_the_budget_runs_all() {
        const ITEMS: usize = 300;
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        let (items, rx) = mpsc::unbounded_channel();
        for _ in 0..ITEMS {
            items.send("item").expect("send");
        }
        ctx.spawn_stream(
            tokio_stream::wrappers::UnboundedReceiverStream::new(rx),
            |item, act: &mut Log, _| act.0.push(item),
        );
        // One task poll: the passes run until the budget is used up.
        std::future::poll_fn(|cx| {
            while ctx.poll_pass(&mut act, cx) {}
            Poll::Ready(())
        })
        .await;
        let ran = act.0.len();
        assert!(0 < ran && ran < ITEMS, "{ran} items in one task poll");
        until_ran(&mut act, &mut ctx, ITEMS).await;
        assert_eq!(ITEMS, act.0.len());
    }

    #[tokio::test]
    async fn stream_end_drops_the_stream() {
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        ctx.spawn_stream(futures::stream::iter(["a"]), |item, act: &mut Log, _| {
            act.0.push(item);
        });
        until_idle(&mut act, &mut ctx).await;
        assert_eq!(vec!["a"], act.0);
    }

    /// A spawn costs one allocation, a stream item none.
    #[test]
    fn alloc_spawn_and_stream_item() {
        let mut cx = Context::from_waker(std::task::Waker::noop());
        let mut act = Log::default();
        let mut ctx: Ctx<Log> = Ctx::new();
        // Room for the entries, so that the list does not grow while measured.
        ctx.entries
            .reserve(2 * crate::util::alloc_count::RUNS as usize + 2);
        let ((), spawn) = crate::util::alloc_count::measure(|| {
            ctx.spawn(async {}, |(), act: &mut Log, _| act.0.clear());
        });
        assert_eq!(1, spawn.blocks, "{spawn:?}");
        while ctx.poll_pass(&mut act, &mut cx) {}
        assert!(ctx.is_idle());
        // One item on each poll.
        let mut ready = false;
        let items = futures::stream::poll_fn(move |_| {
            ready = !ready;
            if ready {
                Poll::Ready(Some("item"))
            } else {
                Poll::Pending
            }
        });
        ctx.spawn_stream(items, |item, act: &mut Log, _| act.0.push(item));
        assert!(ctx.poll_pass(&mut act, &mut cx), "merged");
        let ((), item) = crate::util::alloc_count::measure(|| {
            act.0.clear();
            ctx.poll_pass(&mut act, &mut cx);
            assert_eq!(act.0, ["item"]);
        });
        assert_eq!(0, item.blocks, "{item:?}");
    }

    /// Model test: futures and streams, with callbacks and handlers that cancel entries, make
    /// entries ready, start new ones and stop the actor. A handler runs before a pass
    /// (`Run::Idle`), as a message does. An entry started by a callback or a handler gets
    /// callbacks with actions too, up to `SCRIPTS` entries in all.
    ///
    /// Paths of [`Ctx`] and the actions that reach them:
    ///
    /// - `push` in a pass: `Start` in a callback. The entry waits for the next pass.
    /// - `push` between passes: `Start` in a handler, and the entries at the start. The entry
    ///   waits for the pass after the next one.
    /// - `push` gives each entry a new id: `Cancel` of an ended entry, while later entries run.
    /// - `cancel` of a handle without an entry: `Cancel` of a future after its callback ran,
    ///   and a second `Cancel` of the same entry.
    /// - `cancel` with `Run::Idle`, index before `merged`: `Cancel` in a handler of an entry
    ///   that a pass has polled.
    /// - `cancel` with `Run::Idle`, index at or after `merged`: `Cancel` in a handler of an
    ///   entry started by a handler, before the pass that merges it.
    /// - `cancel` with `Run::Polled`, index before `running`: `Cancel` in a callback of an
    ///   earlier entry.
    /// - `cancel` with `Run::Polled`, index at `running`: `CancelOwn`, or `Cancel` of the entry
    ///   in its own callback.
    /// - `cancel` with `Run::Polled`, index after `running` and before `merged`: `Cancel` in a
    ///   callback of a later entry that the pass polls.
    /// - `cancel` with `Run::Polled`, index at or after `merged`: `Cancel` in a callback of an
    ///   entry started in the same pass, or started by the handler before it.
    /// - `cancel` with `Run::Canceled`, index before, at and after `running`: `CancelOwn`,
    ///   then `Cancel` in the same callback.
    /// - `remove` with index before `merged`: each `cancel` of a merged entry, and the end of
    ///   an entry in a pass.
    /// - `remove` with index at or after `merged`: each `cancel` of an entry that is not merged.
    /// - `poll_pass` with stop before the pass: `Stop` in a handler.
    /// - `poll_pass` with stop in a callback: `Stop` in a callback.
    /// - `poll_pass` with the polled entry canceled: `Cancel` of the entry in its own callback.
    /// - `poll_pass` with an entry that ended: a future after its callback.
    /// - `poll_pass` with an entry that is `Pending`: a future that is not ready, and a stream.
    /// - `poll_pass` with entries before the polled one canceled: `Cancel` in a callback of an
    ///   earlier entry.
    /// - `poll_pass` merges the new entries at the end: `Start` in a callback or a handler.
    /// - `poll_pass` returns whether an entry was started or canceled: `Start` and `Cancel`.
    ///   Without that, the loop of passes ends with work left, or runs to the pass limit.
    /// - Stream drain until `Pending`: a stream with more than one item, and `Ready` of a
    ///   stream in its own callback.
    /// - Stream drain ends at a stop or cancel: `Stop` or `Cancel` of its own entry in a stream
    ///   callback.
    ///
    /// The slot without an entry in `poll_pass` is not reached: only the polled entry has
    /// none, and passes do not nest.
    // The `#[proptest]` macro writes paths that the lint finds too long.
    #[allow(unused_qualifications)]
    mod model {
        use super::*;
        use proptest::prelude::*;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::task::{Wake, Waker};
        use test_strategy::proptest;

        /// Entries at the start.
        const ENTRIES: usize = 6;
        /// Entries with actions in their callbacks: the entries at the start, then the first
        /// started ones.
        const SCRIPTS: usize = ENTRIES + 4;
        /// Entries that `Cancel` and `Ready` can name. The ones after `SCRIPTS` are started
        /// entries without actions, or entries that do not exist.
        const TARGETS: usize = SCRIPTS + 2;
        /// Most items of a stream at the start, and callbacks with actions of a stream.
        const ITEMS: usize = 3;
        /// Passes with a handler before them.
        const HANDLERS: usize = 4;

        #[derive(Debug, Clone, Copy)]
        enum Action {
            /// Cancel an entry. Its handle is kept after the entry has ended or was canceled.
            Cancel(usize),
            /// Cancel the entry of the callback. Does nothing in a handler.
            CancelOwn,
            /// Make a future ready, or send one more item to a stream.
            Ready(usize),
            /// Start a future, or a stream with `items` items. The future is ready when
            /// `items` is not 0.
            Start {
                stream: bool,
                items: usize,
            },
            Stop,
        }

        /// An action. `stop` is the weight of `Stop`.
        fn action(stop: u32) -> impl Strategy<Value = Action> {
            prop_oneof![
                8 => (0..TARGETS).prop_map(Action::Cancel),
                3 => Just(Action::CancelOwn),
                8 => (0..TARGETS).prop_map(Action::Ready),
                4 => (any::<bool>(), 0..=ITEMS)
                    .prop_map(|(stream, items)| Action::Start { stream, items }),
                stop => Just(Action::Stop),
            ]
        }

        /// The actions of each callback of an entry, by item number.
        fn script() -> impl Strategy<Value = Vec<Vec<Action>>> {
            prop::collection::vec(prop::collection::vec(action(2), 0..3), ITEMS)
        }

        /// How the test makes an entry ready.
        enum Input {
            /// Sender of a future, until it is ready.
            Future(Option<oneshot::Sender<()>>),
            /// Sender of a stream. Each item is its number.
            Stream(mpsc::UnboundedSender<usize>),
        }

        /// State of the test for one entry.
        struct Tracked {
            input: Input,
            /// Id of the handle, kept after the entry has ended or was canceled.
            id: u64,
            /// The first pass that polls the entry.
            polled_from: usize,
            /// For each output (of the future, or each stream item), the first pass that begins
            /// with the output ready.
            ready_from: Vec<usize>,
            /// Callbacks that ran.
            runs: usize,
            /// The callback of the future has run.
            ended: bool,
            canceled: bool,
        }

        #[derive(Default)]
        struct Model {
            /// In start order, as in [`Ctx`].
            entries: Vec<Tracked>,
            /// The actions of the callbacks of entry `n` are `scripts[n]`.
            scripts: Vec<Vec<Vec<Action>>>,
            /// The pass that runs now, or the next pass in a handler.
            pass: usize,
            /// `(pass, entry)` for each callback, in the order they ran.
            log: Vec<(usize, usize)>,
            /// A callback or a handler stopped the actor.
            stopped: bool,
        }

        type Shared = Rc<RefCell<Model>>;

        /// Counts the wakes of the task.
        struct Count(AtomicUsize);

        impl Wake for Count {
            fn wake(self: Arc<Self>) {
                self.wake_by_ref();
            }

            fn wake_by_ref(self: &Arc<Self>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        /// Start the next entry: a future, or a stream with `items` items. The future is ready
        /// when `items` is not 0.
        fn start(model: &Shared, m: &mut Model, ctx: &mut Ctx<Log>, stream: bool, items: usize) {
            let n = m.entries.len();
            let script = m.scripts.get(n).cloned().unwrap_or_default();
            let shared = Rc::clone(model);
            let (input, handle) = if stream {
                let (tx, rx) = mpsc::unbounded_channel();
                for item in 0..items {
                    tx.send(item).expect("send");
                }
                let handle = ctx.spawn_stream(
                    tokio_stream::wrappers::UnboundedReceiverStream::new(rx),
                    move |item: usize, _, ctx| {
                        let actions = script.get(item).map_or(&[][..], Vec::as_slice);
                        run(&shared, n, actions, ctx);
                    },
                );
                (Input::Stream(tx), handle)
            } else {
                let (tx, rx) = oneshot::channel();
                let tx = if items == 0 {
                    Some(tx)
                } else {
                    tx.send(()).expect("send");
                    None
                };
                let handle = ctx.spawn(rx, move |_, _, ctx| {
                    let actions = script.first().map_or(&[][..], Vec::as_slice);
                    run(&shared, n, actions, ctx);
                });
                (Input::Future(tx), handle)
            };
            let outputs = if stream {
                items
            } else {
                usize::from(items > 0)
            };
            m.entries.push(Tracked {
                input,
                id: handle.0,
                // A pass merges the entries started before its end; the next pass polls them.
                polled_from: m.pass + 1,
                ready_from: vec![m.pass; outputs],
                runs: 0,
                ended: false,
                canceled: false,
            });
        }

        /// Apply `action`. An output it makes ready is ready from pass `ready_from`.
        fn apply(
            model: &Shared,
            m: &mut Model,
            ctx: &mut Ctx<Log>,
            action: Action,
            ready_from: usize,
        ) {
            match action {
                Action::Cancel(t) => {
                    if let Some(e) = m.entries.get_mut(t) {
                        ctx.cancel(SpawnHandle(e.id));
                        e.canceled |= !e.ended;
                    }
                }
                // A callback applies it as `Cancel` of its entry.
                Action::CancelOwn => {}
                Action::Ready(t) => {
                    let Some(e) = m.entries.get_mut(t) else {
                        return;
                    };
                    match &mut e.input {
                        Input::Future(tx) => {
                            if let Some(tx) = tx.take() {
                                e.ready_from.push(ready_from);
                                let _ = tx.send(());
                            }
                        }
                        Input::Stream(tx) => {
                            // A canceled stream has dropped its receiver.
                            let _ = tx.send(e.ready_from.len());
                            e.ready_from.push(ready_from);
                        }
                    }
                }
                Action::Start { stream, items } => start(model, m, ctx, stream, items),
                Action::Stop => {
                    ctx.stop();
                    m.stopped = true;
                }
            }
        }

        /// A callback of entry `n`.
        fn run(model: &Shared, n: usize, actions: &[Action], ctx: &mut Ctx<Log>) {
            let mut m = model.borrow_mut();
            let pass = m.pass;
            assert!(!m.stopped, "entry {n} ran after stop");
            let e = &mut m.entries[n];
            assert!(!e.canceled, "entry {n} ran after its cancel");
            assert!(e.polled_from <= pass, "entry {n} ran before it was merged");
            assert!(
                e.runs < e.ready_from.len(),
                "entry {n} ran without an output"
            );
            e.runs += 1;
            m.log.push((pass, n));
            for &action in actions {
                let action = match action {
                    Action::CancelOwn => Action::Cancel(n),
                    action => action,
                };
                apply(model, &mut m, ctx, action, pass + 1);
            }
            let e = &mut m.entries[n];
            if matches!(e.input, Input::Future(_)) {
                e.ended = true;
            }
        }

        #[proptest]
        fn each_ready_entry_runs_in_the_first_pass_that_can_run_it(
            stream: [bool; ENTRIES],
            // Items of a stream. A future is ready when this is not 0.
            #[strategy(prop::array::uniform6(0..=ITEMS))] items: [usize; ENTRIES],
            #[strategy(prop::collection::vec(script(), SCRIPTS))] scripts: Vec<Vec<Vec<Action>>>,
            // The actions of the handler before each pass.
            #[strategy(prop::collection::vec(
                prop::collection::vec(action(1), 0..3),
                HANDLERS
            ))]
            handlers: Vec<Vec<Action>>,
        ) {
            let model = Shared::default();
            let mut ctx: Ctx<Log> = Ctx::new();
            {
                let mut m = model.borrow_mut();
                m.scripts = scripts;
                for n in 0..ENTRIES {
                    start(&model, &mut m, &mut ctx, stream[n], items[n]);
                }
            }
            let count = Arc::new(Count(AtomicUsize::new(0)));
            let waker = Waker::from(Arc::clone(&count));
            let mut cx = Context::from_waker(&waker);
            let mut act = Log::default();
            // After the handlers, a pass without a start, a cancel or a wake is the last one:
            // no wake is lost.
            for pass in 0.. {
                prop_assert!(pass < 1000, "passes");
                count.0.store(0, Ordering::Relaxed);
                {
                    let mut m = model.borrow_mut();
                    m.pass = pass;
                    for &action in handlers.get(pass).map_or(&[][..], Vec::as_slice) {
                        apply(&model, &mut m, &mut ctx, action, pass);
                    }
                }
                let changed = ctx.poll_pass(&mut act, &mut cx);
                let m = model.borrow();
                if m.stopped {
                    break;
                }
                // Each output that was ready when the pass began, of an entry that the pass
                // polls, has run.
                for (n, e) in m.entries.iter().enumerate() {
                    if e.canceled || pass < e.polled_from {
                        continue;
                    }
                    let due = e.ready_from.iter().filter(|&&r| r <= pass).count();
                    prop_assert!(
                        due <= e.runs,
                        "pass {}: entry {} ran {} of {} outputs",
                        pass,
                        n,
                        e.runs,
                        due
                    );
                }
                if pass + 1 >= handlers.len() && !changed && count.0.load(Ordering::Relaxed) == 0 {
                    break;
                }
            }
            let m = model.borrow();
            for (&(pass_a, a), &(pass_b, b)) in m.log.iter().zip(m.log.iter().skip(1)) {
                prop_assert!(
                    pass_a < pass_b || (pass_a == pass_b && a <= b),
                    "start order in a pass: {} then {}",
                    a,
                    b
                );
            }
            if !m.stopped {
                // Left: the futures that have not ended and the streams, without the canceled
                // ones.
                let left = m.entries.iter().filter(|e| !e.canceled && !e.ended).count();
                prop_assert_eq!(left, ctx.entries.len(), "entries left");
                // No wake is lost: each output that was made ready has run.
                for (n, e) in m.entries.iter().enumerate() {
                    if !e.canceled {
                        prop_assert_eq!(e.ready_from.len(), e.runs, "entry {}", n);
                    }
                }
            }
        }
    }
}
