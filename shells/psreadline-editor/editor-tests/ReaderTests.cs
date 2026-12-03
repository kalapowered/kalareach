// The reader state machine, the guard, the loop and the stamped read
using System;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.PowerShell;
using Microsoft.PowerShell.Internal;
using Xunit;
using static KalaReach.Tests.Rec;

namespace KalaReach.Tests
{
    [Collection("machine")]
    public class StateMachine
    {
        private const int Idle = PSConsoleReadLine.KrIdle, Asked = PSConsoleReadLine.KrAsked, Reading = PSConsoleReadLine.KrReading,
            Waiting = PSConsoleReadLine.KrWaiting, Stopping = PSConsoleReadLine.KrStopping, Done = PSConsoleReadLine.KrDone, Closed = PSConsoleReadLine.KrClosed;

        private static string Dequeue(Machine m) { return m.Q.Dequeue().KeyChar.ToString(); }

        [Fact]
        public void P1_ask_key_done_take_and_a_second_read_follows()
        {
            using var m = new Machine();
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            m.C.Push(K('a'));
            m.WaitState(Done);
            Assert.Equal("a", Dequeue(m));
            Assert.True(m.S.KalaReachTakeDone());
            Assert.Equal(Idle, m.State);
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            m.C.Push(K('b'));
            m.WaitState(Done);
            Assert.Equal("b", Dequeue(m));
            Assert.Equal(2, m.C.ReadKeyCalls);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P2_park_from_idle_is_true_and_changes_nothing()
        {
            using var m = new Machine();
            m.Ctx();                                      // the reader's context: one read, serving the request
            Assert.True(PSConsoleReadLine.KalaReachPark());
            Assert.Equal(Idle, m.State);
            Assert.Equal(0, m.C.KeyAvailableCalls + m.C.ReadKeyCalls);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P3_park_from_asked_withdraws_and_the_stale_wake_reads_nothing()
        {
            using var m = new Machine();
            m.Ctx();                                      // the reader's context: one read, serving the request
            var hold = m.Hold("take");
            Assert.True(m.S.KalaReachAsk());
            m.WaitThreadAt("take");
            Assert.Equal(Asked, m.State);
            Assert.True(PSConsoleReadLine.KalaReachPark());
            Assert.Equal(Idle, m.State);
            hold.Set();
            Assert.True(Wait.Holds(() => m.State == Idle, 150));
            Assert.Equal(0, m.C.KeyAvailableCalls + m.C.ReadKeyCalls);
            m.C.Push(K('a'));
            Assert.True(Wait.Holds(() => m.State == Idle && m.C.ReadKeyCalls == 0, 100));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P4_park_while_reading_is_false_and_the_key_is_delivered_once()
        {
            using var m = new Machine();
            m.Ctx();                                      // the reader's context: one read, serving the request
            m.C.ReadGate = new ManualResetEventSlim(false);
            m.C.Push(K('a'));
            Assert.True(m.S.KalaReachAsk());
            Assert.True(Wait.Until(() => m.C.ReadKeyCalls == 1));
            Assert.Equal(Reading, m.State);
            Assert.False(PSConsoleReadLine.KalaReachPark());
            Assert.Equal(Reading, m.State);
            m.C.ReadGate.Set();
            m.WaitState(Done);
            Assert.Equal("a", Dequeue(m));
            Assert.Empty(m.Q);
            Assert.Equal(1, m.C.ReadKeyCalls);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P5_park_from_waiting_leaves_with_no_signal_and_a_later_record_is_not_touched()
        {
            using var m = new Machine();
            m.Ctx();                                      // the reader's context: one read, serving the request
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            Assert.True(PSConsoleReadLine.KalaReachPark());
            Assert.Equal(Idle, m.State);
            Assert.False(m.KeyReadSignalled);
            int calls = m.C.KeyAvailableCalls;
            m.C.Push(K('a'));
            Assert.True(Wait.Holds(() => m.C.KeyAvailableCalls == calls && m.C.ReadKeyCalls == 0 && m.State == Idle, 150));
            Assert.Equal(1, m.C.Count);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P6_console_and_stop_together_park_and_the_record_stays()
        {
            using var m = new Machine();
            m.Ctx();                                      // the reader's context: one read, serving the request
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            var hold = m.Hold("woke");
            m.C.Push(K('a'));
            m.WaitThreadAt("woke");
            PSConsoleReadLine._krParkBoundMs = 1500;
            Task<bool> park;
            int calls;
            try
            {
                park = m.AsReader(() => PSConsoleReadLine.KalaReachPark());
                Assert.True(Wait.Until(() => m.State == Stopping));
                calls = m.C.KeyAvailableCalls;
                hold.Set();
                Assert.True(park.Wait(3000) && park.Result);
            }
            finally { PSConsoleReadLine._krParkBoundMs = 50; }
            Assert.Equal(Idle, m.State);
            Assert.Equal(calls, m.C.KeyAvailableCalls);
            Assert.Equal(1, m.C.Count);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P7a_the_bound_passes_before_the_thread_acts_the_park_is_false_and_nothing_gives_the_right_back()
        {
            using var m = new Machine();
            m.Ctx();                                      // the reader's context: one read, serving the request
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            var hold = m.Hold("woke");
            var park = m.AsReader(() => PSConsoleReadLine.KalaReachPark());
            m.WaitThreadAt("woke");
            Assert.True(park.Wait(2000));
            Assert.False(park.Result);
            Assert.Equal(Stopping, m.State);              // the bound decided nothing: the revoke stands
            Assert.Equal(1, m.S._krBounds);
            hold.Set();
            Assert.True(Wait.Until(() => m.State == Idle, 3000), "the thread did not leave Stopping: state " + m.State);   // on its own wake, and it does not read
            Assert.True(Wait.Holds(() => m.State == Idle, 150));
            Assert.Equal(0, m.C.ReadKeyCalls);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P7b_the_thread_acts_first_the_park_returns_true()
        {
            using var m = new Machine();
            m.Ctx();                                      // the reader's context: one read, serving the request
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            var atBound = m.Gate(); var go = m.Gate();
            // The park waits for Idle first, so force the bound: hold the thread, let the clock pass, then let both act.
            var hold = m.Hold("woke");
            m.OnSeam = s => { if (s == "bound") { atBound.Set(); go.Wait(); } };
            var park = m.AsReader(() => PSConsoleReadLine.KalaReachPark());
            Assert.True(atBound.Wait(2000));
            hold.Set();
            Assert.True(Wait.Until(() => m.State == Idle));
            go.Set();
            Assert.True(park.Wait(2000) && park.Result);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P7c_the_console_closes_at_the_bound_the_park_returns_false()
        {
            using var m = new Machine();
            m.Ctx();                                      // the reader's context: one read, serving the request
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            var atBound = m.Gate(); var go = m.Gate();
            var hold = m.Hold("woke");
            m.OnSeam = s => { if (s == "bound") { atBound.Set(); go.Wait(); } };
            var park = m.AsReader(() => PSConsoleReadLine.KalaReachPark());
            Assert.True(atBound.Wait(2000));
            Env.Get<ManualResetEvent>(m.S, "_closingWaitHandle").Set();
            hold.Set();
            Assert.True(Wait.Until(() => m.State == Closed));
            go.Set();
            Assert.True(park.Wait(2000));
            Assert.False(park.Result);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P8_a_stale_stop_hint_in_waiting_is_ignored()
        {
            using var m = new Machine();
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            m.S._krStop.Set();
            Assert.True(Wait.Holds(() => m.State == Waiting, 150));
            m.C.Push(K('a'));
            m.WaitState(Done);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P9_park_in_done_is_true_with_no_second_read_and_the_guard_is_non_zero()
        {
            using var m = new Machine();
            m.Ctx();                                      // the reader's context: one read, serving the request
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            m.C.Push(K('a'));
            m.WaitState(Done);
            Assert.True(PSConsoleReadLine.KalaReachPark());
            Assert.Equal(Done, m.State);
            Assert.Equal(1, m.C.ReadKeyCalls);
            Assert.Single(m.Q);
            Assert.NotEqual(0, PSConsoleReadLine.KalaReachInputPending());
            Assert.Empty(m.Finish());
        }

        [Theory]
        [InlineData("waiting")]
        [InlineData("idle")]
        [InlineData("stopping")]
        public void P10_closing_ends_the_thread_without_a_signal_or_an_empty_dequeue(string where)
        {
            using var m = new Machine();
            m.Ctx();
            var closing = Env.Get<ManualResetEvent>(m.S, "_closingWaitHandle");
            if (where != "idle")
            {
                Assert.True(m.S.KalaReachAsk());
                m.WaitState(Waiting);
            }
            if (where == "stopping")
            {
                var hold = m.Hold("woke");
                var park = m.AsReader(() => PSConsoleReadLine.KalaReachPark());
                m.WaitThreadAt("woke");
                closing.Set();
                hold.Set();
                Assert.True(park.Wait(2000));
            }
            else
            {
                closing.Set();
            }
            Assert.True(Wait.Until(() => m.ThreadEnded));
            Assert.Equal(Closed, m.State);
            Assert.False(m.KeyReadSignalled);
            Assert.Empty(m.Q);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P11_park_accept_ask_park_accept()
        {
            using var m = new Machine(engine: true);
            Hook.OnRequest = () => { PSConsoleReadLine.KalaReachPark(); Env.Set(m.S, "_inputAccepted", true); };   // a launch: the module parks the thread, the line is accepted
            for (int round = 0; round < 2; round++)
            {
                var read = m.Read();
                Assert.True(Wait.Until(() => m.State == Waiting), "round " + round + " state " + m.State);
                m.S.KalaReachWake();
                Assert.True(Assert.ThrowsAsync<LineAcceptedException>(async () => await read).Wait(3000), "round " + round + ": the accept did not end the read");
                Assert.Equal(Idle, m.State);                      // parked: nobody reads until the next head asks
                Assert.Equal(0, m.S._krReads);
                Env.Set(m.S, "_inputAccepted", false);
            }
            Hook.OnRequest = null;
            var last = m.Read();
            m.C.Push(K('x'));
            Assert.True(last.Wait(3000));
            Assert.Equal('x', last.Result.KeyChar);
            Assert.Equal(1, m.C.ReadKeyCalls);                    // the parked thread never read; the key was read once
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P12_a_refused_launch_leaves_the_editor_reading_again_with_no_key_needed()
        {
            using var m = new Machine(engine: true);
            bool parkedOnce = false;
            Hook.OnRequest = () => { PSConsoleReadLine.KalaReachPark(); parkedOnce = true; };   // the module parks, then refuses: accepts nothing
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => parkedOnce));
            m.WaitState(Waiting);                                  // the head asked again after the refusal
            Assert.Empty(m.Violations);                            // no wait was entered with the thread idle
            m.C.Push(K('k'));
            Assert.True(read.Wait(3000));
            Assert.Equal('k', read.Result.KeyChar);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P13_park_with_a_nested_read_active_is_false_and_changes_nothing()
        {
            using var m = new Machine();
            var outer = m.Read(top: true);
            Assert.True(Wait.Until(() => m.State == Waiting));
            var inner = m.Read(top: false, pipeline: false);
            Assert.True(Wait.Until(() => m.S._krReads == 2));
            m.Ctx(reads: 2, serving: 1);                 // serving, on this thread: only the second read makes the park false
            Assert.False(PSConsoleReadLine.KalaReachPark());
            Assert.Equal(Waiting, m.State);
            Assert.Equal(0, m.S._krWakes);                // nothing was stopped, so the thread made no hint and no reader woke
            m.C.Push(K('a'));
            Assert.True(Task.WaitAny(new Task[] { outer, inner }, 3000) != -1, "neither read took the key");
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P14_park_with_no_read_active_is_false_and_changes_nothing()
        {
            using var m = new Machine();
            m.Ctx(reads: 0, serving: 1);
            Assert.False(PSConsoleReadLine.KalaReachPark());
            Assert.Equal(Idle, m.State);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P15_park_outside_a_serve_is_false_and_changes_nothing()
        {
            using var m = new Machine();
            m.Ctx(reads: 1, serving: 0);
            Assert.False(PSConsoleReadLine.KalaReachPark());
            Assert.Equal(Idle, m.State);
            Assert.Empty(m.Finish());
        }

        // The park answers to the thread that serves the request. A park from another thread while a serve runs is false and changes
        // nothing (it could pause and then move the word under the cancel's exchange); the serve's own thread parks as before.
        [Fact]
        public void P17_a_park_from_another_thread_during_a_serve_is_false_and_changes_nothing()
        {
            using var m = new Machine();
            m.Ctx();                                      // this thread serves the request
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            var other = Task.Run(() => PSConsoleReadLine.KalaReachPark());
            Assert.True(other.Wait(2000));
            Assert.False(other.Result);
            Assert.Equal(Waiting, m.State);               // the thread keeps its right: nothing was withdrawn
            Assert.Equal(0, m.S._krBounds);
            Assert.True(PSConsoleReadLine.KalaReachPark());
            Assert.Equal(Idle, m.State);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void P16_park_from_asked_while_the_console_closes_is_false()
        {
            using var m = new Machine();
            m.Ctx();
            var hold = m.Hold("take");
            Assert.True(m.S.KalaReachAsk());
            m.WaitThreadAt("take");
            Assert.Equal(Asked, m.State);
            Env.Get<ManualResetEvent>(m.S, "_closingWaitHandle").Set();
            Assert.False(PSConsoleReadLine.KalaReachPark());          // the withdrawal succeeds, and the console is closing
            hold.Set();
            Assert.True(Wait.Until(() => m.ThreadEnded));
            Assert.Empty(m.Finish());
        }
    }

    [Collection("machine")]
    public class Guard
    {
        private const int Idle = PSConsoleReadLine.KrIdle, Waiting = PSConsoleReadLine.KrWaiting, Reading = PSConsoleReadLine.KrReading, Stopping = PSConsoleReadLine.KrStopping, Done = PSConsoleReadLine.KrDone;

        [Fact]
        public void G1_a_key_taken_between_the_two_reads_is_seen_by_the_second()
        {
            using var m = new Machine();
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            m.C.ReadGate = new ManualResetEventSlim(false);
            // The first read of the state sees Waiting. Between the reads the thread wakes, takes the record off the
            // console and holds it: the peek list is empty, the queue and the flag are clear, and only the second
            // read of the state can see the key.
            m.S._krSeamBetweenReads = () =>
            {
                m.S._krSeamBetweenReads = null;
                m.C.Push(K('a'));
                Assert.True(Wait.Until(() => m.C.ReadKeyCalls == 1 && m.C.Count == 0));
            };
            Assert.NotEqual(0, PSConsoleReadLine.KalaReachInputPending());
            m.C.ReadGate.Set();
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void G2_state_reading_is_pending()
        {
            using var m = new Machine();
            m.C.ReadGate = new ManualResetEventSlim(false);
            m.C.Push(K('a'));
            Assert.True(m.S.KalaReachAsk());
            Assert.True(Wait.Until(() => m.C.ReadKeyCalls == 1));
            m.C.Push();
            m.S._krPeek = () => false;
            Assert.Equal(Reading, m.State);
            Assert.NotEqual(0, PSConsoleReadLine.KalaReachInputPending());
            m.C.ReadGate.Set();
            // State Closed is pending too: a closing console never reads clear (the state read twice is Closed both times).
            m.WaitState(Done);
            m.Q.Clear();
            Assert.True(m.S.KalaReachTakeDone());
            Env.Get<ManualResetEvent>(m.S, "_closingWaitHandle").Set();
            m.WaitState(PSConsoleReadLine.KrClosed);
            Assert.NotEqual(0, PSConsoleReadLine.KalaReachInputPending());
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void G3_a_record_in_the_console_with_the_thread_asleep_is_pending()
        {
            using var m = new Machine();
            Assert.Equal(0, PSConsoleReadLine.KalaReachInputPending());
            m.C.Push(K('a'));
            Assert.Equal(Idle, m.State);
            Assert.NotEqual(0, PSConsoleReadLine.KalaReachInputPending());
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void G4_a_queued_key_is_pending()
        {
            using var m = new Machine();
            m.Q.Enqueue(PSKeyInfo.FromConsoleKeyInfo(new ConsoleKeyInfo('a', ConsoleKey.A, false, false, false)));
            Assert.NotEqual(0, PSConsoleReadLine.KalaReachInputPending());
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void G5_the_map_still_holds_an_escape_after_its_timeout_and_the_guard_says_so()
        {
            using var m = new Machine(map: new WindowsAnsiCharMap(30));
            m.C.ReadDelayMs = c => c == '\x1b' ? 3 : 0;
            m.C.Push(K('a'), K('\x1b'));
            var hold = m.Hold("enqueued");
            Assert.True(m.S.KalaReachAsk());
            m.WaitThreadAt("enqueued");
            Thread.Sleep(80);                                    // the escape timeout expires while the thread is held
            hold.Set();
            m.WaitState(Done);
            Assert.Equal("a", m.Q.Dequeue().KeyChar.ToString());
            Assert.True(m.S.KalaReachTakeDone());
            Assert.Equal(0, m.C.Count);
            Assert.Empty(m.Q);
            Assert.NotEqual(0, PSConsoleReadLine.KalaReachInputPending());
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void G7_the_console_filter_counts_a_key_down_and_not_a_modifier_or_a_key_up()
        {
            Env.Ensure();   // the editor's type initializer needs a default runspace when no machine ran before
            Assert.False(PSConsoleReadLine.KalaReachIsReadKeyRecord(1, 0, 0x41, 0));
            Assert.True(PSConsoleReadLine.KalaReachIsReadKeyRecord(1, 1, 0x41, 'a'));
            Assert.False(PSConsoleReadLine.KalaReachIsReadKeyRecord(1, 1, 0x10, 0));
            Assert.False(PSConsoleReadLine.KalaReachIsReadKeyRecord(2, 1, 0x41, 'a'));
            Assert.True(PSConsoleReadLine.KalaReachIsReadKeyRecord(1, 0, 0x12, 'x'));   // an Alt key-up that carries a character
            // The guard reads the same filter through the console's peek: a key-up alone, a modifier and a focus record are clear.
            using var m = new Machine();
            m.C.Push(KeyUp(), Mod(), NoKey());
            Assert.Equal(0, PSConsoleReadLine.KalaReachInputPending());
            m.C.Push(K('a'));
            Assert.NotEqual(0, PSConsoleReadLine.KalaReachInputPending());
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void G9_an_alt_key_up_with_a_char_reaches_the_reader_when_the_runtime_drops_it_in_key_available()
        {
            using var m = new Machine();
            m.C.Runtime8 = true;                                       // .NET 8: KeyAvailable drops the record, ReadKey returns it
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            m.C.Push(AltUp('\u00e9'));
            Assert.True(Wait.Until(() => m.State == Done), "the key was lost: state " + m.State);
            Assert.Equal("\u00e9", m.Q.Dequeue().KeyChar.ToString());
            Assert.Equal(1, m.C.ReadKeyCalls);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void G12_a_modifier_key_down_that_carries_a_character_is_counted_and_reaches_the_reader_when_the_runtime_returns_it()
        {
            using var m = new Machine();
            m.C.Runtime8 = true;                                       // .NET 8: KeyAvailable drops the record, ReadKey returns it
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            m.C.Push(ModChar('x'));
            Assert.True(Wait.Until(() => m.State == Done), "the key was lost: state " + m.State);
            Assert.Equal("x", m.Q.Dequeue().KeyChar.ToString());
            Assert.Equal(1, m.C.ReadKeyCalls);
            Assert.True(PSConsoleReadLine.KalaReachIsReadKeyRecord(1, 1, 0x11, 'x'));   // the .NET 8 ReadKey returns it, so the filter counts it
            Assert.False(PSConsoleReadLine.KalaReachIsReadKeyRecord(1, 1, 0x11, 0));    // with no character it is a modifier alone
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void G13_a_modifier_key_down_that_carries_a_character_holds_the_thread_in_reading_when_the_runtime_skips_it()
        {
            using var m = new Machine();
            m.Ctx();                                                   // the reader's context: one read, serving the request
            m.C.Runtime8 = false;                                      // .NET 9 and 10: ReadKey skips the record that the filter counts
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            m.C.Push(ModChar('x'));
            Assert.True(Wait.Until(() => m.State == Reading), "the counted record did not send the thread into ReadKey: state " + m.State);
            Assert.Equal(1, PSConsoleReadLine.KalaReachInputPending());
            Assert.False(PSConsoleReadLine.KalaReachPark());
            Assert.True(Wait.Holds(() => m.State == Reading && m.Q.Count == 0, 350), "the thread left Reading without a key");   // longer than the reader's 300 ms idle tick
            m.C.Push(K('a'));                                          // the next key that ReadKey returns ends the hold
            Assert.True(Wait.Until(() => m.State == Done), "the key was lost: state " + m.State);
            Assert.Equal("a", m.Q.Dequeue().KeyChar.ToString());
            Assert.Equal(1, m.C.ReadKeyCalls);
            Assert.Empty(m.Q);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void G14_a_request_raised_during_the_hold_of_a_skipped_modifier_record_is_served_after_the_next_key()
        {
            using var m = new Machine(engine: true);
            m.C.Runtime8 = false;                                      // .NET 9 and 10
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.C.Push(ModChar('x'));
            Assert.True(Wait.Until(() => m.State == Reading), "the counted record did not send the thread into ReadKey: state " + m.State);
            m.S.KalaReachWake();                                       // a request raised during the hold
            Assert.True(Wait.Holds(() => Hook.Requests == 0 && m.State == Reading, 350), "the request was served during the hold: state " + m.State);   // longer than the 300 ms tick
            m.C.Push(K('a'));                                          // the next key that ReadKey returns ends the hold
            Assert.True(read.Wait(3000));
            Assert.Equal('a', read.Result.KeyChar);
            Assert.Equal(0, Hook.Requests);                            // a key that waits is read before a request is served
            var next = m.Read(top: true);
            Assert.True(Wait.Until(() => Hook.Requests == 1), "the request raised during the hold was not served after the key");
            m.C.Push(K('b'));
            Assert.True(next.Wait(3000));
            Assert.Equal('b', next.Result.KeyChar);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void G8_a_repeat_count_leaves_the_guard_pending_and_the_next_read_brings_the_rest_in_order()
        {
            using var m = new Machine();
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            m.C.Push(new Rec { Ch = 'r', Repeat = 3 });
            m.WaitState(Done);
            Assert.Equal("r", m.Q.Dequeue().KeyChar.ToString());
            Assert.True(m.S.KalaReachTakeDone());
            Assert.False(m.C.Peek());                                  // the cache is invisible to the peek
            Assert.NotEqual(0, PSConsoleReadLine.KalaReachInputPending());
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Done);
            var rest = string.Concat(m.Q.Select(k => k.KeyChar));
            Assert.Equal("rr", rest);
            Assert.Empty(m.Finish());
        }

        // A thread that is Stopping may hold a record in hand that no flag shows: the guard counts it like Reading, during the
        // park, after the park's bound (nothing gives the right back) and until the thread leaves Stopping.
        [Fact]
        public void G10_state_stopping_is_pending_until_the_thread_leaves_it()
        {
            using var m = new Machine();
            m.Ctx();                                      // the reader's context: one read, serving the request
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Waiting);
            var hold = m.Hold("woke");
            int atBound = -1;
            // The guard is asked on the serve's own thread, the thread of the park: at its bound (the seam), and after it returns.
            m.OnSeam = n => { if (n == "bound") atBound = PSConsoleReadLine.KalaReachInputPending(); };
            var park = m.AsReader(() => (PSConsoleReadLine.KalaReachPark(), PSConsoleReadLine.KalaReachInputPending()));
            m.WaitThreadAt("woke");
            Assert.Equal(Stopping, m.State);
            Assert.True(park.Wait(2000));
            Assert.False(park.Result.Item1);
            Assert.Equal(Stopping, m.State);
            Assert.NotEqual(0, atBound);                                         // while the park waited, at its bound
            Assert.NotEqual(0, park.Result.Item2);                               // after its bound
            hold.Set();
            Assert.True(Wait.Until(() => m.State == Idle, 3000), "the thread left Stopping: state " + m.State);
            var clear = m.AsReader(() => PSConsoleReadLine.KalaReachInputPending());
            Assert.True(clear.Wait(2000));
            Assert.Equal(0, clear.Result);                                       // the thread left Stopping: clear
            Assert.Empty(m.Finish());
        }

        // The guard answers to the thread that serves the request. A call from another thread while a serve runs answers pending,
        // whatever the word, the console and the queue say (a second writer of the word could move it under the cancel's read).
        [Fact]
        public void G11_a_guard_call_from_another_thread_during_a_serve_is_pending_whatever_the_word_says()
        {
            using var m = new Machine();
            m.Ctx();                                      // this thread serves the request; the thread is Idle, the console empty
            Assert.Equal(Idle, m.State);
            Assert.Equal(0, PSConsoleReadLine.KalaReachInputPending());          // the serve's own thread: clear
            var other = Task.Run(() => PSConsoleReadLine.KalaReachInputPending());
            Assert.True(other.Wait(2000));
            Assert.NotEqual(0, other.Result);                                    // another thread: pending
            Assert.Equal(Idle, m.State);
            Assert.Empty(m.Finish());
        }
    }

    [Collection("machine")]
    public class Loop
    {
        private const int Idle = PSConsoleReadLine.KrIdle, Asked = PSConsoleReadLine.KrAsked, Reading = PSConsoleReadLine.KrReading,
            Waiting = PSConsoleReadLine.KrWaiting, Stopping = PSConsoleReadLine.KrStopping, Done = PSConsoleReadLine.KrDone, Closed = PSConsoleReadLine.KrClosed;
        private static string Dequeue(Machine m) { return m.Q.Dequeue().KeyChar.ToString(); }

        [Fact]
        public void L1_a_request_that_cannot_run_gives_one_return_of_the_wait_and_no_spin()
        {
            using var m = new Machine(engine: true);
            m.C.ReadGate = new ManualResetEventSlim(false);
            m.C.Push(K('a'));
            var read = m.Read();
            Assert.True(Wait.Until(() => m.C.ReadKeyCalls == 1));          // the thread holds a key in transit: the guard is pending
            int before = m.S._krWakes;
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => m.S._krWakes == before + 1));
            Assert.True(Wait.Holds(() => m.S._krWakes == before + 1, 200));
            Assert.Equal(0, Hook.Requests);
            m.C.ReadGate.Set();
            Assert.True(read.Wait(3000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L2_idle_still_ticks_under_a_request_every_50_ms()
        {
            using var m = new Machine(engine: true);
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            var end = DateTime.UtcNow.AddMilliseconds(1300);
            while (DateTime.UtcNow < end) { m.S.KalaReachWake(); Thread.Sleep(50); }
            Assert.InRange(Hook.Idles, 3, 6);  // ticks about every 300 ms
            Assert.InRange(Hook.Requests, 10, 40);
            m.C.Push(K('a'));
            Assert.True(read.Wait(3000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L3_a_request_never_reaches_dequeue()
        {
            using var m = new Machine(engine: true);
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            int before = m.S._krWakes;
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => m.S._krWakes >= before + 1), "the request did not wake the wait");   // the wake itself, not the 300 ms tick
            Assert.True(Wait.Until(() => Hook.Requests == 1));
            Assert.True(Wait.Holds(() => !read.IsCompleted, 150), "the request ended the read");
            m.C.Push(K('a'));
            Assert.True(read.Wait(3000));
            Assert.Equal('a', read.Result.KeyChar);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L4_a_read_that_is_not_the_top_level_defers_and_the_next_top_level_read_serves()
        {
            using var m = new Machine(engine: true);
            var chord = m.Read(top: false);
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Holds(() => Hook.Requests == 0 && m.S._krDeferred == 1, 250), "a read that is not the top level claimed the request");   // neither the action nor the claim
            m.C.Push(K('a'));
            Assert.True(chord.Wait(3000));
            var next = m.Read(top: true);
            Assert.True(Wait.Until(() => Hook.Requests == 1));
            m.C.Push(K('b'));
            Assert.True(next.Wait(3000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L5_an_accepting_idle_subscriber_then_20_keys_each_once_and_in_order()
        {
            using var m = new Machine(engine: true);
            Hook.OnIdle = () => { Env.Set(m.S, "_inputAccepted", true); };
            var first = m.Read();
            Assert.True(Assert.ThrowsAsync<LineAcceptedException>(async () => await first).Wait(3000), "the accepting idle handler did not end the read");
            Assert.Equal(0, m.S._krReads);                              // the exit by exception gave the count back
            Env.Set(m.S, "_inputAccepted", false);
            Hook.OnIdle = null;
            m.S.KalaReachWake();                                        // a request waits: the next top-level read serves it
            var typed = "abcdefghijklmnopqrst";
            var got = new System.Text.StringBuilder();
            foreach (char c in typed)
            {
                var r = m.Read();
                if (got.Length == 0) Assert.True(Wait.Until(() => Hook.Requests == 1, 2000), "the next top-level read did not serve the request");
                m.C.Push(K(c));
                Assert.True(r.Wait(3000));
                got.Append(r.Result.KeyChar);
            }
            Assert.Equal(typed, got.ToString());
            Assert.Equal(20, m.C.ReadKeyCalls);
            Assert.Equal(1, Hook.Requests);
            Assert.True(Wait.Until(() => m.State == PSConsoleReadLine.KrIdle || m.State == PSConsoleReadLine.KrAsked, 1000), "state " + m.State + " after the last key");
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L6_a_no_key_cycle_with_a_deferred_request_serves_it_once_with_no_spin()
        {
            using var m = new Machine(engine: true);
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            int idlesAtRequest = -1;
            Hook.OnRequest = () => { idlesAtRequest = Hook.Idles; };
            m.C.AvailGate = new ManualResetEventSlim(false);
            m.C.Push(NoKey());                                          // wakes the thread; KeyAvailable holds it in Reading
            Assert.True(Wait.Until(() => m.State == PSConsoleReadLine.KrReading));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => m.S._krWakes >= 1));
            Assert.Equal(0, Hook.Requests);                             // pending: deferred
            int wakes = m.S._krWakes;
            m.C.AvailGate.Set();                                        // KeyAvailable discards the record and reports false
            Assert.True(Wait.Until(() => Hook.Requests == 1, 1500));    // the thread's one signal serves it
            Assert.Equal(0, idlesAtRequest);                            // before the first idle tick: the hint served it, the tick did not
            Assert.True(Wait.Holds(() => Hook.Requests == 1 && m.S._krWakes <= wakes + 3, 300));
            m.C.Push(K('a'));
            Assert.True(read.Wait(3000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L6b_a_delayed_signal_after_service_does_not_serve_again()
        {
            using var m = new Machine(engine: true);
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            Hook.OnRequest = () => { if (Hook.Requests == 1) m.S.KalaReachWake(); };   // new work arrives while the request is served
            m.S.KalaReachWake();                                        // order 1: the flag, then the hint
            Assert.True(Wait.Until(() => Hook.Requests == 2, 1500), "the work that arrived during the service was lost");
            m.S._krRequest.Set();                                       // the thread's late hints for work already served
            m.S._krRequest.Set();
            Assert.True(Wait.Holds(() => Hook.Requests == 2, 250), "a stale hint served again");
            Hook.OnRequest = null;
            m.S._krRequest.Set();                                       // order 2: the hint first ...
            Assert.True(Wait.Holds(() => Hook.Requests == 2 && m.S._krDeferred == 0, 100));
            Interlocked.Exchange(ref m.S._krDeferred, 1);               // ... then the flag alone: the next head serves it, once
            Assert.True(Wait.Until(() => Hook.Requests == 3, 1500));
            Assert.True(Wait.Holds(() => Hook.Requests == 3, 250));
            m.C.Push(K('a'));
            Assert.True(read.Wait(3000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L7_a_key_and_an_expired_deadline_together_the_key_breaks_first_and_no_tick_runs()
        {
            using var m = new Machine(engine: true);
            Hook.OnIdle = () => { Env.Set(m.S, "_inputAccepted", true); };
            int passes = 0;
            m.OnSeam = s => { if (s == "head" && Interlocked.Increment(ref passes) == 1) { Thread.Sleep(450); } };
            var read = m.Read();
            Assert.True(Wait.Until(() => passes == 1));
            m.C.Push(K('a'));                                           // the key arrives while the reader is held past its deadline
            Assert.True(Wait.Until(() => read.IsCompleted, 3000), "the read did not end");
            Assert.False(read.IsFaulted, "the idle tick ran before the key and accepted the line");   // a faulted read is a failed assertion here, not a thrown exception
            Assert.Equal('a', read.Result.KeyChar);
            Assert.Equal(0, Hook.Idles);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L8_a_cancel_requested_before_a_deferred_serve_serves_nothing()
        {
            using var m = new Machine(engine: true);
            var cts = new CancellationTokenSource();
            Env.Set(m.S, "_cancelReadCancellationToken", cts.Token);
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            cts.Cancel();
            m.S.KalaReachWake();
            Assert.True(Wait.Holds(() => Hook.Requests == 0 && m.S._krDeferred == 1, 250), "a cancelled read served the request");   // neither the claim nor the action
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L9_a_nested_read_inside_an_idle_action_leaves_the_outer_read_able_to_get_a_key()
        {
            using var m = new Machine(engine: true);
            int nested = 0, maxReads = 0;
            char nestedKey = '?';
            m.OnSeam = n => { if (n == "head" && Thread.CurrentThread.ManagedThreadId == m.ReaderThreadId) maxReads = Math.Max(maxReads, Volatile.Read(ref m.S._krReads)); };
            Hook.OnIdle = () =>
            {
                if (Interlocked.Increment(ref nested) != 1) return;
                try
                {
                    m.C.Push(K('n'));
                    nestedKey = PSConsoleReadLine.ReadKey(false).KeyChar;     // an editor function that reads one key, on the reader's own thread, inside the tick
                }
                catch (Exception e) { Hook.Error = e.ToString(); }
            };
            var outer = m.Read();
            Assert.True(Wait.Until(() => nestedKey != '?' || Hook.Error != null, 4000), "the idle action did not finish");
            Assert.Null(Hook.Error);
            Assert.Equal('n', nestedKey);
            Assert.Equal(2, maxReads);                   // the nested read was the second active read
            Hook.OnIdle = null;
            Assert.True(Wait.Until(() => m.State == Waiting || m.State == PSConsoleReadLine.KrAsked || m.State == PSConsoleReadLine.KrReading), "state " + m.State + " error " + Hook.Error);
            m.C.Push(K('o'));                            // a key typed with no request
            Assert.True(outer.Wait(1000));
            Assert.Equal('o', outer.Result.KeyChar);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L10_a_nested_read_at_top_level_is_not_served_while_nested()
        {
            using var m = new Machine(engine: true);
            int once = 0, nested = 0, claimsNested = 0;
            m.OnSeam = n => { if (n == "claimed" && Volatile.Read(ref nested) == 1) Interlocked.Increment(ref claimsNested); };
            Hook.OnIdle = () =>
            {
                if (Interlocked.Increment(ref once) != 1) return;
                try
                {
                    Task.Run(() => { Thread.Sleep(150); m.C.Push(K('n')); });   // the key arrives while the nested read waits
                    m.S.KalaReachWake();                                      // a request waits while the nested read runs
                    Volatile.Write(ref nested, 1);
                    PSConsoleReadLine.ReadKey(true);                          // a nested prompt passes the top-level argument, but it is the second read
                    Volatile.Write(ref nested, 0);
                    if (Hook.Requests != 0 || m.S._krDeferred != 1 || claimsNested != 0) Hook.Error = "served while nested";
                }
                catch (Exception e) { Hook.Error = e.ToString(); }
            };
            var outer = m.Read();
            Assert.True(Wait.Until(() => once >= 1 && Hook.Requests == 1, 4000), "requests " + Hook.Requests + " reads " + m.S._krReads + " state " + m.State + " error " + Hook.Error);
            Assert.Null(Hook.Error);                     // no claim and no action while nested; the outer read served it afterwards
            m.C.Push(K('o'));
            Assert.True(outer.Wait(3000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L11_the_action_runs_inside_the_serve_on_the_reader_thread_before_the_serve_returns()
        {
            using var m = new Machine(engine: true);
            int actionThread = -1, serving = -1, reads = -1, idles = -1, atDispatched = -1;
            Hook.OnRequest = () => { actionThread = Thread.CurrentThread.ManagedThreadId; serving = m.S._krServing; reads = m.S._krReads; idles = Hook.Idles; };
            m.OnSeam = n => { if (n == "dispatched") atDispatched = Hook.Requests; };
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.Starve();                                  // no pool thread is free: only the reader's own thread can run the action
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => atDispatched >= 0, 1500), "the serve did not finish");
            Assert.Equal(1, atDispatched);               // the action had run when the serve ended
            Assert.Equal(m.ReaderThreadId, actionThread);
            Assert.Equal(1, serving);
            Assert.Equal(1, reads);
            Assert.Equal(0, idles);                      // not at an idle tick
            m.C.Push(K('a'));
            Assert.True(read.Wait(3000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L12_dispatch_held_after_the_claim_then_cancel_the_action_still_runs_inside_the_serve_once()
        {
            using var m = new Machine(engine: true);
            var cts = new CancellationTokenSource();
            Env.Set(m.S, "_cancelReadCancellationToken", cts.Token);
            var at = m.Gate(); var go = m.Gate();
            int actionThread = -1, serving = -1, reads = -1, atDispatched = -1;
            Hook.OnRequest = () => { actionThread = Thread.CurrentThread.ManagedThreadId; serving = m.S._krServing; reads = m.S._krReads; };
            m.OnSeam = n => { if (n == "claimed") { at.Set(); go.Wait(); } else if (n == "dispatched") atDispatched = Hook.Requests; };
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(at.Wait(2000), "no claim");
            Assert.Equal(0, m.S._krDeferred);            // the claim is made; the action has not run
            Assert.Equal(0, Hook.Requests);
            m.Starve();                                  // the dispatch is held: nothing on the pool can run
            cts.Cancel();                                // the read is cancelled between the claim and the dispatch
            go.Set();
            Assert.True(Wait.Until(() => atDispatched >= 0, 1500), "the serve did not finish");
            Assert.Equal(1, atDispatched);               // a claimed request runs inside its own serve
            Assert.Equal(m.ReaderThreadId, actionThread);
            Assert.Equal(1, serving);
            Assert.Equal(1, reads);
            Assert.True(Wait.Holds(() => Hook.Requests == 1, 450), "the action ran again after the serve");   // past one idle tick
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L13_the_serve_runs_from_the_head_of_the_wait_only()
        {
            using var m = new Machine(engine: true);
            var sites = new System.Collections.Concurrent.ConcurrentBag<string>();
            m.OnSeam = n => { if (n == "claimed") sites.Add(new System.Diagnostics.StackTrace().ToString().Contains("KalaReachHead") ? "head" : "elsewhere"); };
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => !sites.IsEmpty, 1500));
            Assert.Equal("head", sites.First());
            m.C.Push(K('a'));
            Assert.True(read.Wait(3000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L14_an_action_that_reads_a_key_nests_inside_the_serve_and_serves_nothing()
        {
            using var m = new Machine(engine: true);
            int ran = 0, maxReads = 0;
            char nestedKey = '?'; bool servedWhileNested = false; int claims = 0, claimsAtNestedEnd = -1;
            m.OnSeam = n =>
            {
                if (n == "head" && Thread.CurrentThread.ManagedThreadId == m.ReaderThreadId) maxReads = Math.Max(maxReads, Volatile.Read(ref m.S._krReads));
                else if (n == "claimed") Interlocked.Increment(ref claims);
            };
            Hook.OnRequest = () =>
            {
                if (Interlocked.Increment(ref ran) != 1) return;
                try
                {
                    Task.Run(() => { Thread.Sleep(150); m.C.Push(K('n')); });   // the key arrives while the nested read waits
                    m.S.KalaReachWake();                                      // more work arrives; the action then reads a key
                    nestedKey = PSConsoleReadLine.ReadKey(true).KeyChar;
                    claimsAtNestedEnd = Volatile.Read(ref claims);
                    servedWhileNested = Hook.Requests != 1 || m.S._krDeferred != 1 || claimsAtNestedEnd != 1;   // the one claim is the outer serve's
                }
                catch (Exception e) { Hook.Error = e.ToString(); }
            };
            var outer = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => nestedKey != '?' || Hook.Error != null, 3000));
            Assert.Null(Hook.Error);
            Assert.Equal('n', nestedKey);
            Assert.False(servedWhileNested);
            Assert.Equal(2, maxReads);
            Assert.True(Wait.Until(() => Hook.Requests == 2, 1500));      // the second request is served by the outer read afterwards, once
            Assert.True(Wait.Holds(() => Hook.Requests == 2, 250));
            m.C.Push(K('o'));
            Assert.True(outer.Wait(3000));
            Assert.Equal('o', outer.Result.KeyChar);
            Assert.Empty(m.Finish());
        }

        // ---- the host's request: token, backlog, stop, no subscriber, bounded re-arm ----------------

        // The engine runs no queued action while it runs another event action, so a request served from inside an idle action
        // (the engine busy with an action ahead of it) is queued and not run by the serve's pipeline: a deterministic backlog.
        private static readonly System.Reflection.MethodInfo ServeMethod = typeof(PSConsoleReadLine).GetMethod("KalaReachServe", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic);

        [Fact]
        public void L15_a_request_served_behind_a_running_action_never_acts_outside_its_serve_and_is_served_again()
        {
            using var m = new Machine(engine: true);
            int outside = 0, once = 0, atEnd = -1, flagAtEnd = -1, servingAtEnd = -1, untaken = -1;
            Hook.OnRequest = () => { if (Thread.CurrentThread.ManagedThreadId != m.ReaderThreadId || m.S._krServing != 1 || m.S._krReads != 1 || m.S._krServeOwner != m.ReaderThreadId) Interlocked.Increment(ref outside); };
            Hook.OnIdle = () =>
            {
                if (Interlocked.Increment(ref once) != 1) return;
                m.S.KalaReachWake();
                ServeMethod.Invoke(m.S, new object[] { true });          // the engine runs this idle action: the serve's pipeline runs no queued action
                atEnd = Hook.Requests; flagAtEnd = m.S._krDeferred; servingAtEnd = m.S._krServing; untaken = m.S._krUntaken;
            };
            var read = m.Read();
            Assert.True(Wait.Until(() => flagAtEnd >= 0, 4000), "the idle action did not serve");
            Assert.Equal(0, atEnd);                            // the action stood behind the running one: it did not run inside the serve
            Assert.Equal(1, flagAtEnd);                        // the request is not lost: its flag is set again
            Assert.Equal(1, untaken);
            Assert.Equal(0, servingAtEnd);
            Assert.True(Wait.Until(() => Hook.Lates >= 1, 3000), "the stale action never ran");        // it runs after the idle action returned, with a dead token
            Assert.True(Wait.Until(() => Hook.Requests == 1, 3000), "the request was not served again");   // by the next head
            Assert.True(Wait.Holds(() => Hook.Requests == 1, 400));
            Assert.Equal(0, outside);                          // every action that acted ran on the reader thread inside a serve of one read
            m.C.Push(K('a'));
            Assert.True(read.Wait(3000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L15b_a_serve_that_ends_in_an_accepted_line_keeps_the_request_and_its_action_never_acts_late()
        {
            using var m = new Machine(engine: true);
            int outside = 0, once = 0, atEnd = -1, flagAtEnd = -1, servingAtEnd = -1, readsAtEnd = -1; Exception thrown = null;
            Hook.OnRequest = () => { if (Thread.CurrentThread.ManagedThreadId != m.ReaderThreadId || m.S._krServing != 1 || m.S._krReads != 1 || m.S._krServeOwner != m.ReaderThreadId) Interlocked.Increment(ref outside); };
            Hook.OnIdle = () =>
            {
                if (Interlocked.Increment(ref once) != 1) return;
                m.S.KalaReachWake();
                Env.Set(m.S, "_inputAccepted", true);                    // an earlier action accepted the line
                try { ServeMethod.Invoke(m.S, new object[] { true }); }
                catch (System.Reflection.TargetInvocationException e) { thrown = e.InnerException; }
                Env.Set(m.S, "_inputAccepted", false);
                atEnd = Hook.Requests; flagAtEnd = m.S._krDeferred; servingAtEnd = m.S._krServing; readsAtEnd = m.S._krReads;
            };
            var read = m.Read();
            Assert.True(Wait.Until(() => flagAtEnd >= 0, 4000), "the idle action did not serve");
            Assert.IsType<LineAcceptedException>(thrown);      // the serve ends in the accept, not in the request
            Assert.Equal(0, atEnd);
            Assert.Equal(1, flagAtEnd);                        // the request is kept for the next serve
            Assert.Equal(0, servingAtEnd);
            Assert.Equal(1, readsAtEnd);                       // the read's own count is untouched
            Assert.True(Wait.Until(() => Hook.Requests == 1, 3000), "the next head did not serve the request");
            Assert.True(Wait.Until(() => Hook.Lates >= 1, 3000), "the stale action never ran");
            Assert.True(Wait.Holds(() => Hook.Requests == 1, 400));
            Assert.Equal(0, outside);
            m.C.Push(K('b'));
            Assert.True(read.Wait(3000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L16_a_request_with_no_subscriber_keeps_its_flag_and_generates_nothing_until_one_exists()
        {
            using var m = new Machine(engine: true);
            Env.Script("Get-EventSubscriber -SourceIdentifier KalaReach.ReaderRequest -Force | Unregister-Event -Force");
            int claims = 0; bool register = false;
            m.OnSeam = n =>
            {
                if (n == "claimed") Interlocked.Increment(ref claims);
                else if (n == "head" && register && Thread.CurrentThread.ManagedThreadId == m.ReaderThreadId) { register = false; Env.RegisterRequest(nested: true); }
            };
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Holds(() => claims == 0 && m.S._krDeferred == 1, 700), "a request with no subscriber was claimed");   // past two ticks
            register = true;                                   // a subscriber appears at the next head
            Assert.True(Wait.Until(() => Hook.Requests == 1, 2000), "the subscriber was not served");
            Assert.Equal(0, m.S._krDeferred);
            Assert.True(Wait.Holds(() => Hook.Requests == 1 && claims == 1, 500));
            m.C.Push(K('a'));
            Assert.True(read.Wait(3000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L17_an_action_that_never_takes_the_request_is_tried_a_bounded_number_of_times_one_tick_apart_and_dropped()
        {
            using var m = new Machine(engine: true);
            Env.Script("Get-EventSubscriber -SourceIdentifier KalaReach.ReaderRequest -Force | Unregister-Event -Force");
            Env.RegisterRequest(action: "[KalaReach.Tests.Hook]::Late()");          // a subscriber that never takes the token
            var times = new System.Collections.Concurrent.ConcurrentQueue<long>();
            m.OnSeam = n => { if (n == "claimed") times.Enqueue(System.Diagnostics.Stopwatch.GetTimestamp()); };
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => m.S._krDropped == 1, 5000), "the request was never given up");
            Assert.Equal(1 + PSConsoleReadLine.KrRearmLimit, times.Count);
            Assert.Equal(0, m.S._krDeferred);                  // dropped: the flag is clear
            var t = times.ToArray();
            for (int i = 1; i < t.Length; i++) Assert.True((t[i] - t[i - 1]) * 1000.0 / System.Diagnostics.Stopwatch.Frequency >= 150, "a re-armed serve came sooner than a tick: the re-arm carried a hint");
            Assert.True(Wait.Holds(() => times.Count == 1 + PSConsoleReadLine.KrRearmLimit && m.S._krDropped == 1, 700));
            Assert.Equal(0, Hook.Requests);
            m.C.Push(K('a'));
            Assert.True(read.Wait(3000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L18_a_pipeline_stop_raised_at_the_seam_cancels_the_read_the_request_is_kept_and_its_action_never_acts_late()
        {
            using var m = new Machine(engine: true);
            bool stopOnce = true;
            m.OnSeam = n => { if (n == "invoke" && stopOnce) { stopOnce = false; Env.Set(m.S, "_inputAccepted", true); throw new System.Management.Automation.PipelineStoppedException(); } };
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => read.IsCompleted, 3000), "the stop did not end the read");
            Assert.IsType<OperationCanceledException>(read.Exception?.InnerException);      // a cancellation, not an error and not an accept
            Assert.Equal(0, m.S._krReads); Assert.Equal(0, m.S._krServing); Assert.Equal(0, m.S._krServeOwner);
            Assert.Equal(1, m.S._krDeferred);                  // the request was not taken: it is kept for the next read
            Assert.Equal(0, m.S._krUntaken);                   // and the stop does not count toward the limit
            Assert.Equal(0, Hook.Requests);                    // the abandoned action did not act
            Env.Set(m.S, "_inputAccepted", false);
            var next = m.Read();
            Assert.True(Wait.Until(() => Hook.Requests == 1, 3000), "the next read did not serve the request");
            Assert.True(Hook.Lates >= 1, "the abandoned action did not find a dead token");
            Assert.True(Wait.Holds(() => Hook.Requests == 1, 400));
            m.C.Push(K('a'));
            Assert.True(next.Wait(3000));
            Assert.Empty(m.Finish());
        }

        // A stop that ends a read leaves the key thread disarmed: a key typed after the cancel stays in the console.
        [Fact]
        public void L20_a_stop_disarms_the_key_thread_and_a_key_typed_after_the_cancel_stays_in_the_console()
        {
            using var m = new Machine(engine: true);
            bool stopOnce = true;
            m.OnSeam = n => { if (n == "invoke" && stopOnce) { stopOnce = false; throw new System.Management.Automation.PipelineStoppedException(); } };
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => read.IsCompleted, 3000), "the stop did not end the read");
            Assert.IsType<OperationCanceledException>(read.Exception?.InnerException);
            Assert.True(Wait.Until(() => m.State == Idle, 3000), "the producer did not leave Stopping: state " + m.State);   // disarmed: it waits for no key
            m.C.Push(K('a'));                                  // a key typed after the cancel
            Assert.True(Wait.Holds(() => m.C.Count == 1 && m.Q.Count == 0 && m.State == Idle, 400), "the cancelled producer took a key");
            var next = m.Read();                               // the next read asks again and gets the key once
            Assert.True(next.Wait(3000));
            Assert.Equal('a', next.Result.KeyChar);
            Assert.Equal(0, m.C.Count);
            Assert.Empty(m.Finish());
        }

        // A key that arrives with the stop: the thread stands at its wake with the record in the console while the stop disarms it.
        [Fact]
        public void L21_a_key_that_arrives_with_the_stop_stays_in_the_console_and_is_read_once()
        {
            using var m = new Machine(engine: true);
            bool stopOnce = true;
            m.OnSeam = n => { if (n == "invoke" && stopOnce) { stopOnce = false; m.C.Push(K('a')); throw new System.Management.Automation.PipelineStoppedException(); } };
            var hold = m.Hold("woke");
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            PSConsoleReadLine._krParkBoundMs = 1500;
            try
            {
                m.S.KalaReachWake();
                Assert.True(Wait.Until(() => m.State == Stopping, 3000), "the stop did not start to disarm the key thread");
                hold.Set();                                    // the thread wakes for the record and finds the stop
                Assert.True(Wait.Until(() => read.IsCompleted, 3000), "the stop did not end the read");
            }
            finally { PSConsoleReadLine._krParkBoundMs = 50; }
            Assert.IsType<OperationCanceledException>(read.Exception?.InnerException);
            Assert.Equal(Idle, m.State);
            Assert.Equal(1, m.C.Count);                        // the record was not taken
            Assert.Empty(m.Q);
            m.S._krSeamGate = null;
            var next = m.Read();
            Assert.True(next.Wait(3000));
            Assert.Equal('a', next.Result.KeyChar);
            Assert.Equal(0, m.C.Count);
            Assert.Empty(m.Finish());
        }

        // A stop that comes after the action took the token and acted (L18 is the order before the take). The engine puts the
        // interrupted action back in its queue and its copy finds a dead token, so the request must be kept for a serve of its own.
        // The stop is raised at the seam right after the serve's pipeline returned: a BeginStop of the outer pipeline does not
        // reach the nested pipeline of the serve in this fixture (the read goes on), and an action's own throw is swallowed by the
        // engine's event manager.
        [Fact]
        public void L22_a_pipeline_stop_raised_at_the_seam_after_the_action_took_the_token_keeps_the_request_too()
        {
            using var m = new Machine(engine: true);
            bool once = true;
            m.OnSeam = n => { if (n == "invoked" && Hook.Requests == 1 && once) { once = false; throw new System.Management.Automation.PipelineStoppedException(); } };
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => read.IsCompleted, 5000), "the stop did not end the read");
            Assert.IsType<OperationCanceledException>(read.Exception?.InnerException);      // a cancellation, not an error and not an accept
            Assert.Equal(0, m.S._krReads); Assert.Equal(0, m.S._krServing);
            Assert.Equal(1, Hook.Requests);                    // the action acted before the stop
            Assert.Equal(1, m.S._krDeferred);                  // the request is kept, as it is when the stop comes before the take
            Assert.Equal(0, m.S._krUntaken);                   // and the stop does not count toward the limit
            Assert.True(Wait.Until(() => m.State == Idle, 3000), "the producer did not leave Stopping: state " + m.State);
            var next = m.Read();
            Assert.True(Wait.Until(() => Hook.Requests == 2, 3000), "the next read did not serve the request again");
            Assert.True(Wait.Holds(() => Hook.Requests == 2, 400));
            m.C.Push(K('a'));
            Assert.True(next.Wait(3000));
            Assert.Empty(m.Finish());
        }

        // A cancel whose bound passes while the thread is held at its wake (the default 50 ms; L21 keeps its 1500 ms): the read ends with
        // the word still Stopping, since the bound decides nothing. A key typed after the cancel stays in the console when the thread is
        // released, the thread goes Stopping to Idle, and the next read gets the key once.
        [Fact]
        public void K1_a_cancel_whose_bound_passes_with_the_thread_held_at_its_wake_leaves_it_stopping_and_a_later_key_stays()
        {
            using var m = new Machine(engine: true);
            bool stopOnce = true;
            m.OnSeam = n => { if (n == "invoke" && stopOnce) { stopOnce = false; throw new System.Management.Automation.PipelineStoppedException(); } };
            var hold = m.Hold("woke");
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => read.IsCompleted, 3000), "the stop did not end the read");
            Assert.IsType<OperationCanceledException>(read.Exception?.InnerException);
            int atReturn = m.State;
            m.C.Push(K('a'));                                  // typed after the cancel
            hold.Set();
            Assert.True(Wait.Until(() => m.State == Idle || m.State == Done, 3000), "the thread did not settle");
            Assert.Equal(1, m.C.Count);                        // the record was not taken
            Assert.Empty(m.Q);
            Assert.Equal(Idle, m.State);
            Assert.Equal(Stopping, atReturn);                  // no rollback at the bound: the right is not given back
            Assert.Equal(1, m.S._krBounds);
            Assert.Equal(0, m.C.ReadKeyCalls);
            m.S._krSeamGate = null;
            var next = m.Read();                               // the next read asks again and gets the key once
            Assert.True(next.Wait(3000));
            Assert.Equal('a', next.Result.KeyChar);
            Assert.Equal(0, m.C.Count);
            Assert.Empty(m.Finish());
        }

        // The thread has taken the right (Reading) and stands in its first check of the console, after the serve claimed the request:
        // the cancel marks Stopping at once (it does not wait for Reading), and a key typed after the cancel is not taken by the check
        // that comes back (the helper reads the word after the console's answer): the thread leaves Stopping for Idle.
        [Fact]
        public void K2_a_cancel_while_the_thread_is_in_its_first_check_marks_it_at_once_and_a_later_key_stays()
        {
            using var m = new Machine(engine: true);
            var avail = m.Gate(); var take = m.Gate();
            m.C.AvailGate = avail;
            m.S._krSeamGate = g => { if (g == "take") take.Wait(); };
            bool stopOnce = true, reached = false;
            m.OnSeam = n =>
            {
                if (n == "claimed")
                {
                    take.Set();                                // the claim is made; the thread now takes the right and stops in its check
                    reached = Wait.Until(() => m.State == Reading && m.C.KeyAvailableCalls >= 1, 3000);
                }
                else if (n == "invoke" && stopOnce) { stopOnce = false; throw new System.Management.Automation.PipelineStoppedException(); }
            };
            var read = m.Read();
            m.WaitState(Asked);
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => read.IsCompleted, 3000), "the stop did not end the read");
            Assert.True(reached, "the thread did not reach its check before the stop");
            Assert.IsType<OperationCanceledException>(read.Exception?.InnerException);
            int atReturn = m.State;
            m.C.Push(K('a'));                                  // typed after the cancel
            avail.Set();                                       // the check returns
            Assert.True(Wait.Until(() => m.State == Idle || m.State == Done, 3000), "the thread did not settle");
            Assert.Equal(1, m.C.Count);                        // the record was not taken
            Assert.Empty(m.Q);
            Assert.Equal(0, m.C.ReadKeyCalls);
            Assert.Equal(Idle, m.State);
            Assert.Equal(Stopping, atReturn);                  // marked at once, before the thread acted
            m.S._krSeamGate = null;
            var next = m.Read();
            Assert.True(next.Wait(3000));
            Assert.Equal('a', next.Result.KeyChar);
            Assert.Equal(0, m.C.Count);
            Assert.Empty(m.Finish());
        }

        // The next three cases move the key thread under a cancel that has read the word. The cancel reads the word (the seam "revoke"
        // comes after the read and before the swap or the exchange), the case holds it there past the bound while the thread moves,
        // and the cancel then acts on a word that is not the one it read. From Asked its swap fails and the next pass reads the new
        // word; from Waiting or Reading its exchange to Stopping does not depend on the word read and returns what the thread held. In
        // both the cancel ends with the right revoked: the word is Stopping when the read ends, a key typed after the cancel stays in
        // the console, and the next read gets it once. The park (cancel false) keeps its swaps and its bound.

        // The cancel read the word Asked; the thread takes the right (Reading, held in its first check) before the swap from Asked.
        [Fact]
        public void K6_a_cancel_whose_swap_from_asked_fails_at_expiry_revokes_the_thread_that_took_the_right()
        {
            using var m = new Machine(engine: true);
            var avail = m.Gate(); var take = m.Gate();
            m.C.AvailGate = avail;
            m.S._krSeamGate = g => { if (g == "take") take.Wait(); };      // the thread stays Asked until the hook lets it take
            bool stopOnce = true, armed = false, held = false, reached = false;
            m.OnSeam = n =>
            {
                if (n == "invoke" && stopOnce) { stopOnce = false; armed = true; throw new System.Management.Automation.PipelineStoppedException(); }
                else if (n == "revoke" && armed && !held)
                {
                    held = true;                                   // the first pass of the cancel has read the word Asked
                    take.Set();
                    reached = Wait.Until(() => m.State == Reading && m.C.KeyAvailableCalls >= 1, 3000);
                    Thread.Sleep(PSConsoleReadLine._krParkBoundMs + 30);   // the bound is over when the swap runs
                }
            };
            var read = m.Read();
            m.WaitState(Asked);
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => read.IsCompleted, 3000), "the stop did not end the read");
            Assert.True(held && reached, "the thread did not take the right while the cancel was held");
            Assert.IsType<OperationCanceledException>(read.Exception?.InnerException);
            int atReturn = m.State;
            m.C.Push(K('a'));                                  // typed after the cancel
            avail.Set();                                       // the check returns
            Assert.True(Wait.Until(() => m.State == Idle || m.State == Done, 3000), "the thread did not settle");
            Assert.Equal(1, m.C.Count);                        // the record was not taken
            Assert.Empty(m.Q);
            Assert.Equal(0, m.C.ReadKeyCalls);
            Assert.Equal(Idle, m.State);
            Assert.Equal(Stopping, atReturn);                  // revoked at expiry: not left Reading
            m.S._krSeamGate = null;
            var next = m.Read();
            Assert.True(next.Wait(3000));
            Assert.Equal('a', next.Result.KeyChar);
            Assert.Equal(0, m.C.Count);
            Assert.Empty(m.Finish());
        }

        // The cancel read the word Waiting; a record that is no key arrives while it runs and wakes the thread (Reading, held in its
        // check) before the exchange; the exchange returns Reading and the cancel returns with the word Stopping.
        [Fact]
        public void K7_a_cancel_that_read_waiting_revokes_the_thread_that_woke_before_the_exchange()
        {
            using var m = new Machine(engine: true);
            var avail = m.Gate();
            bool stopOnce = true, armed = false, held = false, reached = false;
            m.OnSeam = n =>
            {
                if (n == "invoke" && stopOnce) { stopOnce = false; armed = true; throw new System.Management.Automation.PipelineStoppedException(); }
                else if (n == "revoke" && armed && !held)
                {
                    held = true;                                   // the first pass of the cancel has read the word Waiting
                    int calls = m.C.KeyAvailableCalls;
                    m.C.AvailGate = avail;                         // the woken thread stands in its first check
                    m.C.Push(Rec.NoKey());                         // a record that is no key wakes the thread (the peek is false, so the runtime's call is made)
                    reached = Wait.Until(() => m.State == Reading && m.C.KeyAvailableCalls > calls, 3000);
                    Thread.Sleep(PSConsoleReadLine._krParkBoundMs + 30);
                }
            };
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => read.IsCompleted, 3000), "the stop did not end the read");
            Assert.True(held && reached, "the thread did not wake while the cancel was held");
            Assert.IsType<OperationCanceledException>(read.Exception?.InnerException);
            int atReturn = m.State;
            m.C.Push(K('a'));                                  // typed after the cancel, behind the focus record
            avail.Set();                                       // the check returns
            Assert.True(Wait.Until(() => m.State == Idle || m.State == Done, 3000), "the thread did not settle");
            Assert.Equal(1, m.C.Count);                        // the record was not taken
            Assert.Empty(m.Q);
            Assert.Equal(0, m.C.ReadKeyCalls);
            Assert.Equal(Idle, m.State);
            Assert.Equal(Stopping, atReturn);
            m.S._krSeamGate = null;
            var next = m.Read();
            Assert.True(next.Wait(3000));
            Assert.Equal('a', next.Result.KeyChar);
            Assert.Equal(0, m.C.Count);
            Assert.Empty(m.Finish());
        }

        // The cancel read the word Reading; the thread finds nothing and goes Waiting before the exchange; the exchange returns
        // Waiting, sets the stop handle and waits up to the bound for a thread that is held at its wake.
        [Fact]
        public void K8_a_cancel_that_read_reading_revokes_the_thread_that_went_waiting_before_the_exchange()
        {
            using var m = new Machine(engine: true);
            var avail = m.Gate(); var take = m.Gate();
            m.C.AvailGate = avail;
            var woke = m.Gate();
            m.S._krSeamGate = g => { if (g == "take") take.Wait(); else if (g == "woke") woke.Wait(); };   // the revoked thread is held at its wake
            bool stopOnce = true, armed = false, held = false, reached = false, waiting = false;
            m.OnSeam = n =>
            {
                if (n == "claimed")
                {
                    take.Set();                                    // the thread takes the right and stops in its first check
                    reached = Wait.Until(() => m.State == Reading && m.C.KeyAvailableCalls >= 1, 3000);
                }
                else if (n == "invoke" && stopOnce) { stopOnce = false; armed = true; throw new System.Management.Automation.PipelineStoppedException(); }
                else if (n == "revoke" && armed && !held)
                {
                    held = true;                                   // the first pass of the cancel has read the word Reading
                    avail.Set();                                   // the check returns with nothing in the console
                    waiting = Wait.Until(() => m.State == Waiting, 3000);
                    Thread.Sleep(PSConsoleReadLine._krParkBoundMs + 30);
                }
            };
            var read = m.Read();
            m.WaitState(Asked);
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => read.IsCompleted, 3000), "the stop did not end the read");
            Assert.True(reached && held && waiting, "the thread did not go from Reading to Waiting while the cancel was held");
            Assert.IsType<OperationCanceledException>(read.Exception?.InnerException);
            int atReturn = m.State;
            m.C.Push(K('a'));                                  // typed after the cancel
            woke.Set();                                        // the thread wakes on the stop, finds Stopping and goes Idle
            Assert.True(Wait.Until(() => m.State == Idle || m.State == Done, 3000), "the thread did not settle");
            Assert.Equal(1, m.C.Count);                        // the record was not taken
            Assert.Empty(m.Q);
            Assert.Equal(0, m.C.ReadKeyCalls);
            Assert.Equal(Idle, m.State);
            Assert.Equal(Stopping, atReturn);
            m.S._krSeamGate = null;
            var next = m.Read();
            Assert.True(next.Wait(3000));
            Assert.Equal('a', next.Result.KeyChar);
            Assert.Equal(0, m.C.Count);
            Assert.Empty(m.Finish());
        }

        // The thread flips between Waiting and Reading at every pass of the cancel, as repeated records that are no key make it do: the
        // hook at the seam "revoke" wakes it into a check that the case holds (Waiting to Reading) and releases the check with the
        // console empty (Reading to Waiting), 19 flips at most, the last of them into Reading. A swap that expects the word read loses at
        // each flip; the exchange needs one pass whatever the thread does. The thread is held in Reading when the exchange runs: from
        // Waiting the cancel would wait and the thread would go Idle at once, so the word at the return would not show the revoke.
        [Fact]
        public void K9_a_cancel_whose_thread_flips_between_waiting_and_reading_at_every_pass_ends_in_one_exchange_with_the_word_stopping()
        {
            using var m = new Machine(engine: true);
            bool stopOnce = true, armed = false;
            int passes = 0, flips = 0;
            ManualResetEventSlim gate = null;
            m.OnSeam = n =>
            {
                if (n == "invoke" && stopOnce) { stopOnce = false; armed = true; throw new System.Management.Automation.PipelineStoppedException(); }
                else if (n == "revoke" && armed)
                {
                    passes++;
                    if (passes > 19) return;                       // no flip from here: the cancel meets the word as it stands
                    int calls = m.C.KeyAvailableCalls;
                    if (m.State == Waiting)
                    {
                        gate = m.Gate();
                        m.C.AvailGate = gate;                      // the woken thread stands in its check
                        m.C.Push(Rec.NoKey());                     // a record that is no key wakes it (the peek is false, so the runtime's call is made)
                        if (Wait.Until(() => m.State == Reading && m.C.KeyAvailableCalls > calls, 3000)) flips++;
                    }
                    else if (m.State == Reading)
                    {
                        gate.Set();                                // the check returns with the console empty
                        if (Wait.Until(() => m.State == Waiting, 3000)) flips++;
                    }
                }
            };
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => read.IsCompleted, 10000), "the stop did not end the read");
            Assert.IsType<OperationCanceledException>(read.Exception?.InnerException);
            Assert.True(passes <= 2, "the cancel took " + passes + " passes with " + flips + " flips");
            Assert.True(flips >= 1, "the thread did not flip");
            int atReturn = m.State;
            m.C.Push(K('a'));                                  // typed after the cancel
            gate.Set();                                        // the check returns
            Assert.True(Wait.Until(() => m.State == Idle || m.State == Done, 3000), "the thread did not settle");
            Assert.Equal(Stopping, atReturn);                  // revoked while it held the right in Reading
            Assert.Equal(1, m.C.Count);                        // the record was not taken
            Assert.Empty(m.Q);
            Assert.Equal(0, m.C.ReadKeyCalls);
            Assert.Equal(Idle, m.State);
            m.S._krSeamGate = null;
            var next = m.Read();
            Assert.True(next.Wait(3000));
            Assert.Equal('a', next.Result.KeyChar);
            Assert.Equal(0, m.C.Count);
            Assert.Empty(m.Finish());
        }

        // The thread finishes the key it holds between the cancel's read of the word and its exchange: the cancel read Reading (the
        // thread is held at its publication), the hook releases the thread and WAITS until the word is Done, so the exchange returns
        // Done and the restore puts Done back. Without the wait the exchange could win first (Reading), and the thread would write Done
        // itself after the exchange: that order does not run the restore. The key stays queued and the next read gets it once.
        [Fact]
        public void K10_a_cancel_whose_thread_finishes_its_key_before_the_exchange_restores_done_and_the_key_comes_once()
        {
            using var m = new Machine(engine: true);
            var hold = m.Hold("enqueued");
            bool stopOnce = true, armed = false, held = false, reachedDone = false;
            int passes = 0;
            m.OnSeam = n =>
            {
                if (n == "claimed")
                {
                    m.C.Push(new Rec { Ch = 'a', Repeat = 2 });    // the thread wakes, reads one of the pair and holds the key it queued
                    held = Wait.Until(() => m.At == "enqueued", 3000);
                }
                else if (n == "invoke" && stopOnce) { stopOnce = false; armed = true; throw new System.Management.Automation.PipelineStoppedException(); }
                else if (n == "revoke" && armed)
                {
                    passes++;
                    if (passes == 1)
                    {
                        hold.Set();                                // the thread finishes: Reading to Done
                        reachedDone = Wait.Until(() => m.State == Done, 3000);
                    }
                }
            };
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => read.IsCompleted, 3000), "the stop did not end the read");
            Assert.True(held, "the thread did not hold a key at its publication");
            Assert.True(reachedDone, "the thread did not reach Done while the cancel was held");
            Assert.IsType<OperationCanceledException>(read.Exception?.InnerException);
            Assert.Equal(1, passes);                           // one exchange, no second pass
            Assert.Equal(Done, m.State);                       // Stopping was put back to Done
            Assert.Single(m.Q);
            m.S._krSeamGate = null;
            var first = m.Read();                              // the next read gets the key once, and takes Done
            Assert.True(first.Wait(3000));
            Assert.Equal('a', first.Result.KeyChar);
            Assert.Equal(Idle, m.State);
            Assert.Empty(m.Q);
            var second = m.Read();                             // and the rest comes once
            Assert.True(second.Wait(3000));
            Assert.Equal('a', second.Result.KeyChar);
            Assert.Empty(m.Q);
            Assert.Equal(2, m.C.ReadKeyCalls);
            Assert.Empty(m.Finish());
        }

        // The console closes between the cancel's read of the word and its exchange: the hook sets the closing handle and WAITS until
        // the key thread has ended and the word is Closed, so the exchange returns Closed, and only the restore can leave the word
        // Closed (a thread that is still alive would write Closed itself at its exit test). The stop ignores the cancel's result,
        // so the case asserts the word.
        [Fact]
        public void K11_a_cancel_whose_console_closes_before_the_exchange_restores_closed()
        {
            using var m = new Machine(engine: true);
            bool stopOnce = true, armed = false, ended = false, closed = false;
            int passes = 0;
            m.OnSeam = n =>
            {
                if (n == "invoke" && stopOnce) { stopOnce = false; armed = true; throw new System.Management.Automation.PipelineStoppedException(); }
                else if (n == "revoke" && armed)
                {
                    passes++;
                    if (passes == 1)
                    {
                        Env.Get<ManualResetEvent>(m.S, "_closingWaitHandle").Set();
                        ended = Wait.Until(() => m.ThreadEnded, 3000);
                        closed = Wait.Until(() => m.State == Closed, 3000);
                    }
                }
            };
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => read.IsCompleted, 3000), "the stop did not end the read");
            Assert.True(ended && closed, "the key thread did not end with the word Closed while the cancel was held");
            Assert.IsType<OperationCanceledException>(read.Exception?.InnerException);
            Assert.Equal(1, passes);                           // one exchange, no second pass
            Assert.Equal(Closed, m.State);                     // Stopping was put back to Closed
            Assert.Empty(m.Finish());
        }

        // The thread holds a key it has queued (Reading, held at its publication) when the cancel comes: Stopping is marked, and the
        // thread then goes Stopping to Done after it publishes the map flag with the RAW check (the repeat count that the console keeps
        // is invisible to the peek). The next read gets the key once, the guard stays pending after it, and the rest comes in order.
        [Fact]
        public void K3_a_cancel_while_the_thread_holds_a_key_goes_stopping_to_done_and_the_guard_keeps_the_rest()
        {
            using var m = new Machine(engine: true);
            var hold = m.Hold("enqueued");
            bool stopOnce = true, held = false;
            m.OnSeam = n =>
            {
                if (n == "claimed")
                {
                    m.C.Push(new Rec { Ch = 'a', Repeat = 2 });    // the thread wakes, reads one of the pair and holds the key it queued
                    held = Wait.Until(() => m.At == "enqueued", 3000);
                }
                else if (n == "invoke" && stopOnce) { stopOnce = false; throw new System.Management.Automation.PipelineStoppedException(); }
            };
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => read.IsCompleted, 3000), "the stop did not end the read");
            Assert.True(held, "the thread did not hold a key at its publication");
            Assert.IsType<OperationCanceledException>(read.Exception?.InnerException);
            Assert.Equal(Stopping, m.State);                   // marked before the release
            Assert.Single(m.Q);
            hold.Set();
            Assert.True(Wait.Until(() => m.State == Done, 3000), "Stopping did not go to Done: state " + m.State);   // the keys are queued
            Assert.Single(m.Q);
            m.S._krSeamGate = null;
            var first = m.Read();                              // the next read gets the key once, and takes Done
            Assert.True(first.Wait(3000));
            Assert.Equal('a', first.Result.KeyChar);
            Assert.Equal(Idle, m.State);
            Assert.Empty(m.Q);
            Assert.False(m.C.Peek());                          // the repeat cache is invisible to the peek
            Assert.NotEqual(0, PSConsoleReadLine.KalaReachInputPending());
            var second = m.Read();                             // and the rest comes once
            Assert.True(second.Wait(3000));
            Assert.Equal('a', second.Result.KeyChar);
            Assert.Empty(m.Q);
            Assert.Equal(2, m.C.ReadKeyCalls);
            Assert.Empty(m.Finish());
        }

        // A cancel in Asked, with the thread held before its take: Asked goes to Idle and nothing is read.
        [Fact]
        public void K4_a_cancel_in_asked_withdraws_the_ask_and_the_late_thread_reads_nothing()
        {
            using var m = new Machine(engine: true);
            var take = m.Gate();
            m.S._krSeamGate = g => { if (g == "take") take.Wait(); };
            bool stopOnce = true;
            m.OnSeam = n => { if (n == "invoke" && stopOnce) { stopOnce = false; throw new System.Management.Automation.PipelineStoppedException(); } };
            var read = m.Read();
            m.WaitState(Asked);
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => read.IsCompleted, 3000), "the stop did not end the read");
            Assert.IsType<OperationCanceledException>(read.Exception?.InnerException);
            Assert.Equal(Idle, m.State);                       // the ask is withdrawn
            take.Set();                                        // the thread wakes late: its take fails
            Assert.True(Wait.Holds(() => m.State == Idle && m.C.ReadKeyCalls == 0 && m.C.KeyAvailableCalls == 0, 250), "the late thread acted");
            m.C.Push(K('a'));
            Assert.True(Wait.Holds(() => m.C.Count == 1 && m.Q.Count == 0 && m.State == Idle, 300), "the cancelled producer took a key");
            m.S._krSeamGate = null;
            var next = m.Read();
            Assert.True(next.Wait(3000));
            Assert.Equal('a', next.Result.KeyChar);
            Assert.Empty(m.Finish());
        }

        // The Ask of a new read fails while the thread is Stopping (held at its wake). The thread's hint wakes the reader when it leaves
        // Stopping, so the reader asks again at once: the key typed after the cancel is read well before the tick (300 ms).
        [Fact]
        public void K5_a_read_that_starts_while_the_thread_is_stopping_asks_again_at_the_hint_not_at_the_tick()
        {
            using var m = new Machine(engine: true);
            bool stopOnce = true, second = false;
            int stoppingAtHead = -1;
            var headSeen = new ManualResetEventSlim(false);
            m.OnSeam = n =>
            {
                if (n == "invoke" && stopOnce) { stopOnce = false; throw new System.Management.Automation.PipelineStoppedException(); }
                if (n == "head" && second && stoppingAtHead < 0) { stoppingAtHead = m.State; headSeen.Set(); }
            };
            m.HintedIdleAtHead = true;                         // a release that comes before the head's read of the word may find the word Idle, with the thread's hint pending
            var hold = m.Hold("woke");
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => read.IsCompleted, 3000), "the stop did not end the read");
            Assert.Equal(Stopping, m.State);
            m.C.Push(K('a'));                                  // typed after the cancel: it stays in the console
            second = true;
            var next = m.Read();                               // its head asks: the Ask fails in Stopping
            Assert.True(headSeen.Wait(2000), "the next read did not reach its head");
            var clock = System.Diagnostics.Stopwatch.StartNew();
            hold.Set();                                        // within a few milliseconds of the head: the thread leaves Stopping, with its hint
            Assert.True(next.Wait(3000));
            long ms = clock.ElapsedMilliseconds;
            Assert.Equal(Stopping, stoppingAtHead);            // the reader waited with the word Stopping
            Assert.Equal('a', next.Result.KeyChar);
            Assert.True(ms < 200, "the key came after " + ms + " ms: the reader waited for the tick");
            Assert.Equal(0, m.C.Count);
            Assert.Empty(m.Finish());
        }

        // The retry of an action that did not take the request waits for a tick, whatever hints are set.
        [Fact]
        public void L24_a_request_that_comes_before_the_read_and_is_not_taken_is_retried_one_tick_apart()
        {
            using var m = new Machine(engine: true);
            Env.Script("Get-EventSubscriber -SourceIdentifier KalaReach.ReaderRequest -Force | Unregister-Event -Force");
            Env.RegisterRequest(action: "[KalaReach.Tests.Hook]::Late()");          // a subscriber that never takes the token
            var times = new System.Collections.Concurrent.ConcurrentQueue<long>();
            m.OnSeam = n => { if (n == "claimed") times.Enqueue(System.Diagnostics.Stopwatch.GetTimestamp()); };
            m.S.KalaReachWake();                               // the request comes first: the flag and the hint are both set before the read starts
            var read = m.Read();
            Assert.True(Wait.Until(() => m.S._krDropped == 1, 5000), "the request was never given up");
            Assert.Equal(1 + PSConsoleReadLine.KrRearmLimit, times.Count);
            var t = times.ToArray();
            for (int i = 1; i < t.Length; i++) Assert.True((t[i] - t[i - 1]) * 1000.0 / System.Diagnostics.Stopwatch.Frequency >= 150, "a retry came sooner than a tick: a stale hint served it");
            m.C.Push(K('a'));
            Assert.True(read.Wait(3000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L25_a_hint_from_the_key_thread_does_not_serve_a_retry_before_the_tick()
        {
            using var m = new Machine(engine: true);
            Env.Script("Get-EventSubscriber -SourceIdentifier KalaReach.ReaderRequest -Force | Unregister-Event -Force");
            Env.RegisterRequest(action: "[KalaReach.Tests.Hook]::Late()");
            var times = new System.Collections.Concurrent.ConcurrentQueue<long>();
            int pushed = 0;
            m.OnSeam = n =>
            {
                if (n == "claimed") times.Enqueue(System.Diagnostics.Stopwatch.GetTimestamp());
                else if (n == "dispatched" && Interlocked.Increment(ref pushed) == 1) m.C.Push(NoKey());   // the request is armed again: a record that is no key wakes the thread, and it hints
            };
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => m.S._krDropped == 1, 5000), "the request was never given up");
            var t = times.ToArray();
            for (int i = 1; i < t.Length; i++) Assert.True((t[i] - t[i - 1]) * 1000.0 / System.Diagnostics.Stopwatch.Frequency >= 150, "a retry came sooner than a tick: the key thread's hint served it");
            m.C.Push(K('a'));
            Assert.True(read.Wait(3000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L19_the_token_is_taken_once_on_the_reader_thread_inside_its_serve_and_is_dead_after_it()
        {
            using var m = new Machine(engine: true);
            Env.Script("Get-EventSubscriber -SourceIdentifier KalaReach.ReaderRequest -Force | Unregister-Event -Force");
            Env.RegisterRequest(action: "[KalaReach.Tests.Hook]::Seen($Event.SourceArgs[0])");     // the action only hands the token to the case
            object first = null; bool lateTake = true, otherThread = true, once = false, twice = true; int serving = -1, calls = 0;
            Hook.OnSeen = t =>
            {
                if (Interlocked.Increment(ref calls) == 1) { first = t; return; }             // the first serve: the action does not take the token
                serving = m.S._krServing;
                var other = new Thread(() => { otherThread = PSConsoleReadLine.KalaReachTakeRequest(t); }) { IsBackground = true };
                other.Start(); other.Join(2000);
                once = PSConsoleReadLine.KalaReachTakeRequest(t);
                twice = PSConsoleReadLine.KalaReachTakeRequest(t);
            };
            bool seen = false;
            m.OnSeam = n => { if (n == "dispatched" && !seen && first != null) { seen = true; lateTake = PSConsoleReadLine.KalaReachTakeRequest(first); } };   // at the end of the first serve, on the reader's thread
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => Volatile.Read(ref calls) >= 2 && m.S._krServing == 0, 3000), "the request was not armed again after the untaken serve");
            Assert.False(lateTake);                                      // dead after its serve, even on the thread that served
            Assert.False(otherThread);                                   // not on another thread
            Assert.True(once);                                           // once, on the reader's thread, in the serve
            Assert.False(twice);
            Assert.Equal(1, serving);
            Assert.False(PSConsoleReadLine.KalaReachTakeRequest(null));
            Assert.False(PSConsoleReadLine.KalaReachTakeRequest("a string"));
            m.C.Push(K('a'));
            Assert.True(read.Wait(3000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void L14b_work_that_arrives_during_a_serve_and_loses_its_hint_is_served_before_the_tick()
        {
            using var m = new Machine(engine: true);
            var stamps = new System.Collections.Concurrent.ConcurrentQueue<long>();
            Hook.OnRequest = () =>
            {
                stamps.Enqueue(System.Diagnostics.Stopwatch.GetTimestamp());
                if (stamps.Count == 1) { m.S.KalaReachWake(); m.S._krRequest.WaitOne(0); }   // new work arrives, and the nested read of L14 would take its hint
            };
            var read = m.Read();
            Assert.True(Wait.Until(() => m.State == Waiting));
            m.S.KalaReachWake();
            Assert.True(Wait.Until(() => Hook.Requests == 2, 1500), "the second request was not served");
            var s = stamps.ToArray();
            double gap = (s[1] - s[0]) * 1000.0 / System.Diagnostics.Stopwatch.Frequency;
            Assert.True(gap < 150, "the second request waited " + gap.ToString("F0") + " ms: for the tick");
            m.C.Push(K('a'));
            Assert.True(read.Wait(3000));
            Assert.Empty(m.Finish());
        }

        // ---- the key thread's checks of the console: no destructive KeyAvailable on a record that carries a character ----

        [Fact]
        public void G9b_an_alt_key_up_with_a_char_already_in_the_console_at_the_ask_is_read_once()
        {
            using var m = new Machine();
            m.C.Runtime8 = true;
            m.C.Push(AltUp('é'));
            Assert.True(m.S.KalaReachAsk());
            Assert.True(Wait.Until(() => m.State == Done), "the key was lost: state " + m.State);
            Assert.Equal("é", Dequeue(m));
            Assert.Empty(m.Q);
            Assert.Equal(1, m.C.ReadKeyCalls);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void G9c_an_alt_key_up_that_arrives_while_the_thread_publishes_done_is_kept_for_the_next_read()
        {
            using var m = new Machine();
            m.C.Runtime8 = true;
            var hold = m.Hold("enqueued");
            m.C.Push(K('a'));
            Assert.True(m.S.KalaReachAsk());
            m.WaitThreadAt("enqueued");
            m.C.Push(AltUp('é'));                                  // arrives after the read of 'a', before the publication
            hold.Set();
            m.WaitState(Done);
            Assert.Equal("a", Dequeue(m));
            Assert.True(m.S.KalaReachTakeDone());
            Assert.NotEqual(0, PSConsoleReadLine.KalaReachInputPending());   // the character waits in the console
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Done);
            Assert.Equal("é", Dequeue(m));
            Assert.Empty(m.Q);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void G9d_two_records_in_one_batch_the_second_an_alt_key_up_with_a_char_both_arrive_in_order()
        {
            using var m = new Machine();
            m.C.Runtime8 = true;
            m.C.Push(K('a'), AltUp('é'));
            Assert.True(m.S.KalaReachAsk());
            m.WaitState(Done);
            Assert.Equal("aé", string.Concat(m.Q.Select(k => k.KeyChar)));
            Assert.Equal(2, m.C.ReadKeyCalls);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void G9e_an_alt_key_up_with_a_char_that_arrives_while_the_map_waits_in_an_escape_sequence_is_read()
        {
            using var m = new Machine(new EscapeMap());
            m.C.Runtime8 = true;
            m.C.Push(K('\x1b'));
            Assert.True(m.S.KalaReachAsk());
            Assert.True(Wait.Until(() => m.C.KeyAvailableCalls >= 1), "the thread did not poll the console in the escape sequence");
            m.C.Push(AltUp('é'));
            Assert.True(Wait.Until(() => m.State == Done, 3000), "the key was lost: state " + m.State);
            Assert.Equal("\x1bé", string.Concat(m.Q.Select(k => k.KeyChar)));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void E1_a_replaced_console_runs_upstream_code_after_the_attach()
        {
            using var m = new Machine();
            var other = new MockConsole();
            Env.Set(m.S, "_console", other);             // a mock put in place after the attach, as upstream's tests do
            var read = m.Read();
            Thread.Sleep(100);                           // the read is waiting
            other.Push(K('x'));
            Assert.True(read.Wait(3000), "the read waited on the attached console's handle");
            Assert.Equal('x', read.Result.KeyChar);
            Assert.Equal(0, m.S._krReads);               // the patched counters stayed out of it
            Assert.Equal(PSConsoleReadLine.KrIdle, m.State);
            Assert.Equal(0, PSConsoleReadLine.KalaReachInputPending());
            m.Ctx();
            Assert.False(PSConsoleReadLine.KalaReachPark());
            other.Kill();
            Assert.Empty(m.Finish());
        }
    }

    [Collection("machine")]
    public class Stamp
    {
        // A stream as a pipe behaves for the reader thread: Read blocks until the case feeds it a completion (a count, a fault or
        // the end of the stream), and FedAt holds the time of each feed. The blocking Read is the only read the reader makes.
        private sealed class PipeLikeStream : Stream
        {
            private readonly System.Collections.Concurrent.BlockingCollection<Tuple<int, Exception>> _feed = new System.Collections.Concurrent.BlockingCollection<Tuple<int, Exception>>();
            public readonly System.Collections.Concurrent.ConcurrentQueue<long> FedAt = new System.Collections.Concurrent.ConcurrentQueue<long>();
            public int Reads;
            // Byte mode, as a byte-mode pipe: a read returns every byte that waits, up to its buffer, whatever the writes were;
            // the bytes beyond the buffer stay for the next read. Otherwise one write is one read and the rest of a write is dropped.
            public bool ByteMode;
            private int _left;
            public void Feed(int count) { FedAt.Enqueue(System.Diagnostics.Stopwatch.GetTimestamp()); _feed.Add(Tuple.Create<int, Exception>(count, null)); }
            public void Fail(Exception e) { FedAt.Enqueue(System.Diagnostics.Stopwatch.GetTimestamp()); _feed.Add(Tuple.Create<int, Exception>(0, e)); }
            public long Fed(int index) { return FedAt.ToArray()[index]; }
            public override int Read(byte[] buffer, int offset, int count)
            {
                Interlocked.Increment(ref Reads);
                if (ByteMode)
                {
                    if (_left == 0)
                    {
                        Tuple<int, Exception> first;
                        try { first = _feed.Take(); } catch (InvalidOperationException) { return 0; }
                        if (first.Item2 != null) throw first.Item2;
                        _left = first.Item1;
                    }
                    Tuple<int, Exception> more;
                    while (_left < count && _feed.TryTake(out more, 0) && more.Item2 == null) _left += more.Item1;
                    int got = Math.Min(_left, count);
                    _left -= got;
                    for (int i = 0; i < got; i++) buffer[offset + i] = (byte)(i + 1);
                    return got;
                }
                Tuple<int, Exception> next;
                try { next = _feed.Take(); } catch (InvalidOperationException) { return 0; }   // the stream was closed: the end of the stream
                if (next.Item2 != null) throw next.Item2;
                int n = Math.Min(next.Item1, count);
                for (int i = 0; i < n; i++) buffer[offset + i] = (byte)(i + 1);
                return n;
            }
            protected override void Dispose(bool disposing) { _feed.CompleteAdding(); base.Dispose(disposing); }
            public override bool CanRead => true; public override bool CanSeek => false; public override bool CanWrite => false;
            public override long Length => 0; public override long Position { get; set; }
            public override void Flush() { }
            public override long Seek(long offset, SeekOrigin origin) { return 0; }
            public override void SetLength(long value) { }
            public override void Write(byte[] buffer, int offset, int count) { }
        }

        private static double Ms(long from, long to) { return (to - from) * 1000.0 / System.Diagnostics.Stopwatch.Frequency; }

        // Take until at least n chunks have arrived (or the time is up).
        private static System.Collections.Generic.List<KalaReachChunk> TakeAtLeast(KalaReachStampedReader reader, int n, int ms = 2000)
        {
            var got = new System.Collections.Generic.List<KalaReachChunk>();
            Wait.Until(() => { got.AddRange(reader.Take()); return got.Count >= n; }, ms);
            return got;
        }

        [Fact]
        public void S1_the_stamp_is_taken_at_completion_and_the_count_is_the_bytes_read()
        {
            using var m = new Machine();
            using var stream = new PipeLikeStream();
            using var reader = PSConsoleReadLine.KalaReachAttachStream(stream);
            Thread.Sleep(30);
            stream.Feed(5);
            var got = TakeAtLeast(reader, 1);
            Assert.Single(got);
            Assert.Equal(5, got[0].Count);
            Assert.Equal(new byte[] { 1, 2, 3, 4, 5 }, got[0].Data);
            Assert.Null(got[0].Error);
            Assert.InRange(Ms(stream.Fed(0), got[0].Ticks), 0, 50);
            Assert.True(Wait.Until(() => m.S._krDeferred == 1), "the request flag was not set");
            Assert.True(m.S._krRequest.WaitOne(1000));
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void S2_a_consumer_held_for_300_ms_does_not_move_the_stamp()
        {
            using var m = new Machine();
            using var stream = new PipeLikeStream();
            using var reader = PSConsoleReadLine.KalaReachAttachStream(stream);
            stream.Feed(1);
            Thread.Sleep(300);
            var got = TakeAtLeast(reader, 1);
            Assert.InRange(Ms(stream.Fed(0), got[0].Ticks), 0, 50);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void S3_a_faulted_read_gives_a_chunk_with_the_error_wakes_the_reader_and_ends_the_thread()
        {
            using var m = new Machine();
            using var stream = new PipeLikeStream();
            using var reader = PSConsoleReadLine.KalaReachAttachStream(stream);
            stream.Fail(new IOException("pipe closed"));
            var got = TakeAtLeast(reader, 1);
            Assert.IsType<IOException>(got[0].Error);
            Assert.Equal(0, got[0].Count);
            Assert.True(Wait.Until(() => m.S._krDeferred == 1), "the request flag was not set");
            Assert.True(m.S._krRequest.WaitOne(1000));
            Assert.True(Wait.Until(() => !reader.Running, 2000), "the thread read on after a fault");
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void S4_the_stamp_is_taken_at_completion_of_a_stream_that_completes_without_the_pool()
        {
            using var m = new Machine();
            using var stream = new PipeLikeStream();
            using var reader = PSConsoleReadLine.KalaReachAttachStream(stream);
            var starved = new PoolStarved();
            try
            {
                Thread.Sleep(30);
                stream.Feed(8);                          // the I/O completes while no pool thread is free
                Thread.Sleep(600);                       // the bytes wait this long before anything on the pool can look at them
                starved.Release();
                var got = TakeAtLeast(reader, 1);
                double lateMs = Ms(stream.Fed(0), got[0].Ticks);
                Assert.True(lateMs < 100, "the stamp was taken " + lateMs.ToString("F0") + " ms after the I/O completed");
            }
            finally { starved.Release(); }
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void S5_the_end_of_the_stream_gives_a_chunk_of_0_and_the_thread_reads_no_more()
        {
            using var m = new Machine();
            using var stream = new PipeLikeStream();
            using var reader = PSConsoleReadLine.KalaReachAttachStream(stream);
            stream.Feed(0);
            var got = TakeAtLeast(reader, 1);
            Assert.Equal(0, got[0].Count);
            Assert.Null(got[0].Error);
            Assert.True(Wait.Until(() => !reader.Running, 2000), "the thread read on after the end of the stream");
            Assert.Equal(1, stream.Reads);
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void S6_the_detach_ends_the_thread_once_its_read_ends_and_it_never_holds_the_process_open()
        {
            using var m = new Machine();
            var stream = new PipeLikeStream();
            var reader = PSConsoleReadLine.KalaReachAttachStream(stream);
            Assert.True(reader.Running);
            Assert.True(reader.IsBackground);                    // a background thread never holds the process open
            Thread.Sleep(30);                                    // the thread holds a read
            reader.Dispose();                                    // detach with a read in flight: the thread ends with the stream's read
            Assert.True(reader.Running);
            stream.Feed(3);
            Assert.True(Wait.Until(() => !reader.Running, 2000), "the thread outlived the detach");
            Assert.Equal(3, reader.Take().Single().Count);       // a chunk that completed before the thread ended is still taken
            var idleStream = new PipeLikeStream();
            var idle = PSConsoleReadLine.KalaReachAttachStream(idleStream);
            Thread.Sleep(30);
            idle.Dispose();
            idleStream.Dispose();                                // the caller closes the stream: the pending read ends and so does the thread
            Assert.True(Wait.Until(() => !idle.Running, 2000), "an idle thread outlived the close of its stream");
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void S7_bytes_that_arrive_while_a_chunk_waits_for_the_consumer_get_their_own_stamp()
        {
            using var m = new Machine();
            using var stream = new PipeLikeStream();
            using var reader = PSConsoleReadLine.KalaReachAttachStream(stream);
            stream.Feed(3);
            Thread.Sleep(300);                                   // nothing takes the first chunk
            stream.Feed(4);                                      // t1
            Thread.Sleep(150);                                   // the consumer comes 150 ms later
            var got = TakeAtLeast(reader, 2);
            Assert.Equal(2, got.Count);
            Assert.Equal(new[] { 3, 4 }, got.Select(c => c.Count));
            Assert.InRange(Ms(stream.Fed(1), got[1].Ticks), 0, 50);     // not the moment of the take
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void S8_a_full_queue_stops_the_reads_and_the_first_chunk_after_it_carries_the_moment_it_became_full()
        {
            using var m = new Machine();
            using var stream = new PipeLikeStream();
            using var reader = PSConsoleReadLine.KalaReachAttachStream(stream, capacity: 8);
            Thread.Sleep(30);
            stream.Feed(8);                                      // the queue is full at t0
            Assert.True(Wait.Until(() => stream.Reads == 1, 1000));
            Thread.Sleep(50);
            stream.Feed(4);
            Thread.Sleep(250);                                   // these bytes wait in the pipe: no read is pending
            Assert.Equal(1, stream.Reads);                       // a full queue does not read
            var first = TakeAtLeast(reader, 1);
            Assert.Equal(8, first[0].Count);
            var second = TakeAtLeast(reader, 1);
            Assert.Equal(4, second[0].Count);
            Assert.InRange(Ms(stream.Fed(0), second[0].Ticks), 0, 60);   // not the 300 ms later that the read took them
            Assert.Empty(m.Finish());
        }

        [Fact]
        public void S9_every_read_after_a_full_queue_keeps_the_old_stamp_until_a_read_returns_fewer_bytes_than_its_buffer()
        {
            using var m = new Machine();
            using var stream = new PipeLikeStream { ByteMode = true };
            using var reader = PSConsoleReadLine.KalaReachAttachStream(stream, capacity: 8);   // the buffer is 8 bytes
            Thread.Sleep(30);
            stream.Feed(8);                                      // the queue is full at t0
            Assert.True(Wait.Until(() => stream.Reads == 1, 1000));
            Thread.Sleep(50);
            stream.Feed(10);                                     // 16 bytes wait in the pipe, written in two parts: no read is pending
            stream.Feed(6);
            Thread.Sleep(250);
            Assert.Equal(1, stream.Reads);                       // a full queue does not read
            var got = TakeAtLeast(reader, 3);                    // each Take lets the thread read the next 8 bytes: a full buffer, so more may wait
            Assert.Equal(new[] { 8, 8, 8 }, got.Take(3).Select(c => c.Count));
            Assert.True(Ms(stream.Fed(1), got[1].Ticks) <= 60, "the second chunk is younger than the bytes it may hold");
            Assert.True(Ms(stream.Fed(1), got[2].Ticks) <= 60, "the third chunk, read after the queue was full a second time, is younger than the bytes it may hold");
            Thread.Sleep(100);
            stream.Feed(3);                                      // a short read (3 of 8): the pipe was empty, so nothing older waits
            var shortRead = TakeAtLeast(reader, 1);
            Assert.Equal(3, shortRead[0].Count);
            Thread.Sleep(100);
            stream.Feed(2);
            var fresh = TakeAtLeast(reader, 1);
            Assert.Equal(2, fresh[0].Count);
            Assert.InRange(Ms(stream.Fed(4), fresh[0].Ticks), 0, 60);   // after a short read the stamp is the read's own again
            Assert.Empty(m.Finish());
        }

        // The usual fill in production: several short reads reach the capacity. The read that fills the queue sets the stamp although
        // it is short (a short read clears an old stamp, and the capacity check that follows sets the new one).
        [Fact]
        public void S10_a_queue_filled_by_short_reads_gives_the_next_chunk_the_moment_it_became_full()
        {
            using var m = new Machine();
            using var stream = new PipeLikeStream();
            using var reader = PSConsoleReadLine.KalaReachAttachStream(stream, capacity: 8);   // the buffer is 8 bytes
            Thread.Sleep(30);
            stream.Feed(4);                                      // a short read (4 of 8): the queue holds 4
            Assert.True(Wait.Until(() => stream.Reads == 2, 1000));
            stream.Feed(4);                                      // a short read again: the queue is full at t1
            Thread.Sleep(50);
            stream.Feed(2);                                      // these bytes wait in the pipe: no read is pending
            Thread.Sleep(250);
            Assert.Equal(2, stream.Reads);                       // a full queue does not read
            var filled = TakeAtLeast(reader, 2);
            Assert.Equal(new[] { 4, 4 }, filled.Select(c => c.Count));
            var next = TakeAtLeast(reader, 1);
            Assert.Equal(2, next[0].Count);
            Assert.InRange(Ms(stream.Fed(1), next[0].Ticks), 0, 60);     // not the 300 ms later that the read took them
            Assert.Empty(m.Finish());
        }

        // A short read that clears an old stamp and fills the queue in the same read (possible when the capacity is above one buffer
        // and no multiple of it): the stamp is cleared, then set again by that read.
        [Fact]
        public void S11_a_short_read_that_clears_the_old_stamp_and_fills_the_queue_sets_the_new_one()
        {
            using var m = new Machine();
            using var stream = new PipeLikeStream();
            using var reader = PSConsoleReadLine.KalaReachAttachStream(stream, capacity: 10000);   // the buffer is 8192 bytes
            Thread.Sleep(30);
            stream.Feed(8192);                                   // 8192 of 10000: the queue is not full
            Assert.True(Wait.Until(() => stream.Reads == 2, 1000));
            stream.Feed(8192);                                   // a full buffer: 16384 queued, the stamp is set (t1)
            Thread.Sleep(50);
            var filled = TakeAtLeast(reader, 2);                 // Take lets the thread read again; the stamp stays
            Assert.Equal(2, filled.Count);
            Assert.True(Wait.Until(() => stream.Reads == 3, 1000));
            stream.Feed(8192);                                   // a full buffer inside the chain: the stamp is kept, 8192 queued
            Assert.True(Wait.Until(() => stream.Reads == 4, 1000));
            stream.Feed(5000);                                   // a short read: it clears the stamp, and 13192 queued set it again (t3)
            Thread.Sleep(50);
            stream.Feed(1);                                      // waits in the pipe: no read is pending
            Thread.Sleep(250);
            Assert.Equal(4, stream.Reads);                       // a full queue does not read
            var chain = TakeAtLeast(reader, 2);
            Assert.Equal(new[] { 8192, 5000 }, chain.Select(c => c.Count));
            var last = TakeAtLeast(reader, 1);
            Assert.Equal(1, last[0].Count);
            Assert.InRange(Ms(stream.Fed(3), last[0].Ticks), 0, 60);     // the stamp of the read that filled, not the 300 ms later
            Assert.Empty(m.Finish());
        }
    }
}
